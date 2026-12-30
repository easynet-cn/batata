# Consul SDK wire + persisted-state A/B comparison (advisory)

Runs the **unmodified** `consul-go-tests` suite plus a **curated deterministic
state scenario driver** through a dumb HTTP recording proxy against upstream
Consul **2.1.1** and batata, under both ACL profiles. It then diffs the
captured wire offline with a Consul-specific normalization profile and compares
the **persisted terminal state** directly from each registry with a zero-filter
field-level diff and pre/post-restart consistency check — the same state plane
as [`compat/nacos/sdk-diff/`](../../nacos/sdk-diff/README.md).

Behaviour A/B (Phase 1) lives in [`../sdk-ab/`](../sdk-ab/). This harness is
advisory/report-only: not part of `--full` or CI, and its scripts exit 0.

## Design contract

The proxy is a **dumb recorder**: it forwards plain HTTP on 8500 and writes the
raw request/response (method, path, query, headers, base64 body, monotonic
timestamps, and a per-request `req_id` shared by its C2S/S2C records) to
`consul-http.jsonl`. It does not parse payloads, normalize fields, or redact
secrets. All interpretation lives in `scripts/analyze.py`.

`req_id` is required because `go test` runs cases concurrently: a global
chronological C2S/S2C zip misaligns responses across connections. Captures
without `req_id` (older proxies) fall back to chronological zip.

Consul's SDK plane is HTTP-only — there is no Nacos-style Payload gRPC plane,
so this proxy has a single plane. Blocking queries (`?index=&wait=`) are
forwarded verbatim with no proxy-side timeout and are tagged as their own
exchange subtype so long-poll cardinality differences do not produce false
mismatches.

The **persisted-state plane** probes each registry directly on a dedicated
direct host port (never through the proxy and never through an SDK cache),
restarts the registry, and probes it again. Upstream Consul therefore runs in
persistent `agent -server -bootstrap -data-dir=/consul/data` mode with a
volume (dev mode is in-memory and would lose all state on restart), matching
batata's persistent embedded store. `state_diff.py` emits a **zero-filter**
raw field-level diff of everything the server actually persisted, so
wire-green defects in stored KV metadata, sessions, config entries,
intentions, ACL objects and catalog projections are recorded rather than
normalized away.

## Curated state scenarios

`consul-go-tests` uses random keys and wall-clock IDs, which are not comparable
across independent sequential A/B runs. After the suite, the same fixed Go
driver (official `github.com/hashicorp/consul/api`) runs through the proxy on
both sides with fixed `sdkdiff-` / `sdkdiff/` identities:

| # | Scenario | API | Persisted entity |
|---|---|---|---|
| 1 | `kv-put` | `KV().Put` + `Get` | `kv` (`sdkdiff/kv/curated`, value v1, flags 7) |
| 2 | `kv-update` | `KV().Put` + `Get` | `kv` (value v2, flags 9) |
| 3 | `kv-delete` | `KV().Put` + `Delete` + `Get` | deleted key absent |
| 4 | `session-create` | `Session().Create` + `Info` | `sessions` (`sdkdiff-session`, TTL 30s, behavior delete) |
| 5 | `agent-service-register` | `Agent().ServiceRegister` / `ServiceDeregister` | `agent_services` + `catalog_services` |
| 6 | `agent-check-register` | `Agent().CheckRegister` | `agent_checks` |
| 7 | `config-entry` | `ConfigEntries().Set` + `Get` | `config_entries` (`service-defaults/sdkdiff-service`, protocol http) |
| 8 | `connect-intention` | `Connect().IntentionUpsert` + `Intentions` | `intentions` (`sdkdiff-client` → `sdkdiff-service`, allow) |
| 9 | `acl-policy-token` (ACL-on only) | `ACL().PolicyCreate` + `TokenCreate` | `acl_policies`, `acl_tokens` |

`state_probe.py` scopes rows to `--name-prefix sdkdiff-` / `--key-prefix
sdkdiff/` and `--node-name c1` (the configured agent name) and counts skipped
rows in `STATE_HEALTH.scope` rather than silently ignoring them; pass empty
prefixes to compare everything. Config entries are read from upstream's
`GET /v1/config/<kind>` (bare `GET /v1/config` is PUT-only and returns 405 per
`agent/http_register.go`), requiring `service-defaults` and treating other OSS
kinds as best-effort. It records raw verbatim responses (status + parsed JSON)
for `kv`, `sessions`, `config_entries`, `intentions`, `acl_policies`,
`acl_tokens`, `acl_roles`, `acl_binding_rules`, `catalog_services`,
`catalog_nodes`, `agent_services` and `agent_checks`, plus `STATE_HEALTH`
diagnostics. An empty or failing probe is never proof of parity.

`state_diff.py` aligns entities by **business natural keys** (KV key path,
session name/node/behavior/TTL, config entry kind+name, intention
source+destination, ACL name, service/check identity), not server-generated
UUIDs, Raft indexes or array positions. It emits **every** differing field
verbatim — values, flags, tags, meta, rules, policies, timestamps, Raft
indexes, generated IDs, one-sided fields and one-sided entities. Nothing is
whitelisted or normalized away at collection or diff time;
`state-diff-summary.txt` only *labels* rows (`EXPECTED_SCHEMA_SKEW` vs
`DEFECT_CANDIDATE`) so per-cluster Raft indexes and generated UUIDs do not
bury genuine semantic defects. Skew labels are grounded in upstream Consul
2.1.1 source (`agent/structs/structs.go`: `DirEntry` embeds `RaftIndex` and
carries `LockIndex` plus a generated `Session` UUID; `Session` embeds
`RaftIndex` and has a generated `ID`; ACL/intention IDs are server-generated).
Agent-local `agent_services` / `agent_checks` are excluded from restart
consistency (runtime-only projections) but still diffed A/B, matching Nacos's
treatment of runtime naming instances. Per-side restart consistency additionally
ignores `catalog_nodes` container-network fields (`Address`,
`TaggedAddresses.*`, `Meta`, `ID`, node Raft indexes) and catalog service tag
ordering, because podman assigns a new container IP on restart; the A/B
zero-filter diff and all evidence rows remain untouched.

## First convergence findings (`20261230-consul-state-v2`, advisory)

- Curated scenarios: baseline 8/8 (ACL-off) and 9/9 (ACL-on); batata 8/8
  (ACL-off) and 8/9 (ACL-on). The sole batata failure is `acl-policy-token`:
  `CreateTokenRequest` drops the upstream `Name` field while accepting
  `Description`, so `TokenCreate` returns an empty `Name`.
- All four direct probes report probe-level `STATE_HEALTH=OK` both before and
  after restart (no endpoint errors, 1 curated KV row on each side). The
  aggregate `STATE_HEALTH` in `state-diff-summary.txt` is `INCOMPLETE` because
  batata fails restart consistency, matching Nacos's fail-closed convention.
- Restart consistency: `RESTART_CONSISTENCY_BASELINE=OK` for both ACL profiles;
  `RESTART_CONSISTENCY_COMBO=DIFF (persisted_diff_rows=3)` for both —
  `catalog_services`, `config_entries` and `intentions` are present before
  restart and absent after, while KV, sessions and ACL objects survive. This is
  an actionable persistence difference exposed by the new state plane.
- Zero-filter A/B diff (ACL-off): `RAW_EQUAL=52`, `FIELD_DIFF=17`,
  `FIELD_ONLY_BASELINE=12`, `FIELD_ONLY_COMBO=13`, `ENTITY_ONLY_BASELINE=1`,
  `DEFECT_CANDIDATE=20`, `EXPECTED_SCHEMA_SKEW=23`.
  (ACL-on): `RAW_EQUAL=54`, `FIELD_DIFF=18`, `FIELD_ONLY_BASELINE=12`,
  `FIELD_ONLY_COMBO=16`, `ENTITY_ONLY_BASELINE=3`, `ENTITY_ONLY_COMBO=1`,
  `DEFECT_CANDIDATE=26`, `EXPECTED_SCHEMA_SKEW=24`.
- Actionable `DEFECT_CANDIDATE` categories recorded verbatim in
  `state-diff.tsv` / `.jsonl` (not fixed by this harness change): ACL token
  `Name` dropped; upstream `service-intentions` config entry absent on batata;
  `agent_checks.Definition` / `ServiceTags` / `Timeout` projection drift;
  `sessions.Checks` legacy field; `intentions` field set (`SourceType`,
  `Precedence`, `CreatedAt`, `UpdatedAt`, `Description`, `Meta`);
  `acl_policies.Rules` formatting; `catalog_nodes.Meta` (`consul-version`,
  `consul-network-segment`).
- `EXPECTED_SCHEMA_SKEW` labels cover per-cluster Raft indexes (`CreateIndex`,
  `ModifyIndex`), generated UUIDs, config-entry `Hash`, and container-derived
  node `Address` / `TaggedAddresses.*` (upstream `agent/structs/structs.go`).

## Convergence after server fixes (`20261230-consul-state-v4`, advisory)

Server-side fixes driven by v2/v3 evidence:

- **Standalone persistence recovery**: persistent embedded standalone now shares
  the same RocksDB CF layout as the cluster FSM for catalog, health checks,
  config entries, intentions, sessions, KV and ACL (`test_build_inner_standalone_replays_terminal_state`).
- **Config-entry reserved-key stripping**: upstream Go SDK sends
  `CreateIndex: 0` / `ModifyIndex: 0` from `structs.RaftIndex`; `ConfigEntry.extra`
  previously retained them, producing duplicate JSON keys in RocksDB and a
  `duplicate field CreateIndex` deserialization failure on restart. Reserved
  top-level keys are now dropped; `service-defaults` also emits upstream's
  empty `TransparentProxy` / `Expose` / `MeshGateway` structs.
- **ACL contracts**: token `Name` preserved, list endpoints return upstream
  `AclTokenListStub` / `AclPolicyListStub`, timestamps use Go `RFC3339Nano`
  UTC (`Z` suffix).
- **Connect intentions**: upstream `UpdatePrecedence`, `SourceType` and
  `IntentionListStub` field set; legacy intention writes mirror into the
  authoritative `service-intentions` config entry.
- **Agent check / session projections**: `ServiceTags` inherited from the
  owning service, `Definition` stays `{}` and `Timeout` echoes the declared
  duration (`"0s"` when omitted), deprecated `Session.Checks` omitted and
  `ServiceChecks: null` emitted; `AgentService.PeerName` omitted when empty.

v4 results (curated scenarios 8/8 ACL-off and 9/9 ACL-on on both sides):

| Profile | `STATE_HEALTH` | Restart batata | `RAW_EQUAL` | `DEFECT_CANDIDATE` | `EXPECTED_SCHEMA_SKEW` |
|---|---|---|---|---|---|
| ACL-off | `OK` | `OK (persisted_diff_rows=0)` | 62 | 2 | 25 |
| ACL-on | `OK` | `OK (persisted_diff_rows=0)` | 66 | 6 | 31 |

Compared with v2 (`DEFECT_CANDIDATE=20/26`, batata restart `DIFF`) and v3
(`10/12`, restart `DIFF`), v3's missing `service-defaults` after restart is
resolved. The remaining zero-filter evidence rows are:

- `catalog_nodes.Meta` (`consul-version`, `consul-network-segment`): upstream
  autopilot/serf-injected node metadata absent on batata (2 rows, ACL-off).
- `acl_tokens.CreateTime` wall-clock instant and `acl_tokens.Policies`
  server-generated policy UUID (2 rows, ACL-on).
- `agent_checks.Status` / `Output`: runtime probe timing driven by upstream
  `lib.RandomStagger(c.Interval)` (`consul/agent/checks/check.go`); upstream's
  probe fired during the short scenario window while batata's 30s stagger had
  not elapsed yet (2 rows, ACL-on).
- `catalog_services` `"sdkdiff-service-gone": []`: upstream `/v1/catalog/services`
  keeps a named service with zero instances after deregistration, batata drops
  the empty entry (1 row, ACL-on).

Every differing field remains verbatim in `state-diff.tsv` / `.jsonl`; labels
are report-layer triage only and never remove evidence.

## Layout

```text
compat/consul/sdk-diff/
├── README.md
├── proxy/                  # minimal HTTP 8500 recorder (single plane)
│   ├── go.mod
│   └── main.go
├── scenarios/              # curated deterministic state scenario driver
│   ├── Containerfile
│   ├── go.mod / go.sum
│   └── main.go
└── scripts/
    ├── build_images.sh     # proxy + state scenario runner images
    ├── gen_compose.py      # per (combo, acl) compose: consul + proxy + runners
    ├── run_ab.sh           # 4 runs, pre/post restart probes, offline diffs
    ├── analyze.py          # Consul wire normalization profile + verdicts
    ├── state_probe.py      # direct persisted-state collector (zero filter)
    └── state_diff.py       # zero-filter field-level state diff + restart check
```

## Consul normalization profile

Normalized (identifier / dynamic evidence only):
- headers: `X-Consul-Index`, `X-Consul-ContentHash`, `X-Consul-KnownLeader`,
  `X-Consul-LastContact`
- body keys: `CreateIndex`, `ModifyIndex`, `KnownLeader`, `LastContact`, `RaftIndex`,
  `Index` (KV txn CAS/check-index cursor), `LTime` (Serf Lamport clock on user
  events), and generated leaf-cert metadata (`SerialNumber`, `ValidAfter`,
  `ValidBefore`, `ServiceURI`)
- value keys: session/lock/check/accessor/secret IDs, UUIDs, unix-nano test IDs,
  generated `<stem>-<timestamp>-<seq>` names, and 8-char `randomString(8)`
  suffixes that appear only in one side's captures (static Consul vocabulary
  such as `service-defaults` or `mesh-gateway` is preserved)
- PEM blocks (`-----BEGIN ...`): collapsed to `<pem>` (certificates/keys are
  freshly generated per agent)
- Raft/Serf identity fields on `/v1/status/leader`, `/v1/status/peers`,
  `/v1/operator/autopilot/health`, `/v1/operator/raft/configuration`: agent
  address, node name, version, stable-since and Raft index/term are normalized
  while health/leader/voter flags remain semantics
- snapshot archive payloads (request and response): collapsed to
  `<snapshot-archive>` (embedded Raft term/index/state makes byte equality
  between two independent servers impossible; the archive format itself is
  covered by snapshot tests)

NOT normalized (semantics): `status`, `tags`, KV `value`, service port/address,
ACL policy rules, config-entry bodies.

Response comparison uses `status + body` only: gzip bodies are decoded before
normalization, and HTTP infrastructure headers (server security headers, rate
limit counters, diagnostics) are excluded because they differ even for
semantically identical SDK replies. Consul SDK protocol headers
(`X-Consul-Index` / `KnownLeader` / `LastContact`) are normalized and checked
by `sdk-ab`.

## Isolation

| Dimension | consul sdk-diff | consul sdk-ab | nacos harnesses |
|---|---|---|---|
| data / reports | `compat-consul-sdk-diff/` | `compat-consul-sdk-ab/` | `compat-sdk-*`, `compat-yudao` |
| compose project | `consdiff-<acl>-<combo>-<run>` | `sdkabc-...` | `sdkab-*`, `sdkdiff-*`, `ydc_*` |
| host ports | proxy 19220–19223, direct state 19224–19227 | 19120–19123 | 19048–19051, 18848–18855, 18948/18949 |
| images | `batata-consul-diff-proxy:local`, `batata-sdk-diff-consul-state:local` + shared `batata-compat:local`, `batata-sdk-ab-consul-go:local` | runner + batata | nacos images |

## Run

```bash
bash compat/consul/sdk-diff/scripts/build_images.sh
bash compat/consul/sdk-diff/scripts/run_ab.sh 20261216-170000
cat reports/compat-consul-sdk-diff/20261216-170000/summary.txt
```

## Reports

Per ACL profile under `reports/compat-consul-sdk-diff/<run>/<acl>/batata/`:
- `response-diff.tsv` — one row per (exchange, kind, fingerprint) with verdict.
- `response-diff-summary.txt` — verdict counts and capture health.
- `latency-summary.tsv` — advisory p50/p90/max from proxy monotonic clocks;
  never affects a verdict.
- `state/scenario.log` / `state/scenario.rc` — curated state scenario results.
- `state/{pre,post}.json` — raw persisted-state snapshots (direct registry,
  before/after restart).
- `state/{probe-pre,probe-post}.log` — probe health (`STATE_HEALTH`, entity
  counts, skipped scope counts, errors).
- `state/state-diff.tsv` / `.jsonl` — **zero-filter** field-level persisted-state
  diff; `state/state-restart-diff.tsv` — post-restart A/B diff.
- `state/aligned-{baseline,combo}.jsonl` — natural-key aligned record view for
  offline re-derivation.
- `state/state-diff-summary.txt` — `STATE_HEALTH`, restart consistency, verdict
  and label counts, per-field breakdown.
- `state-analyzer.txt` — state analyzer headline included in `summary.txt`.

Verdicts match the Nacos analyzer: `RAW_EQUAL` / `SEMANTIC_EQUAL` (normalized
matches), `COUNT_MORE` / `COUNT_LESS` (same payload, different frequency),
`MISMATCH` (same field shape, different values), `BASELINE_ONLY` / `COMBO_ONLY`
(shape-only differences needing review).

Because `consul-go-tests` was authored against batata's simplified semantics
(see `../sdk-ab/README.md`), wire differences must be triaged with the
behaviour A/B report; a wire `COMBO_ONLY` is not automatically a defect.
