# Consul SDK wire A/B comparison (advisory)

**Phase 2** of the Consul compatibility harness. Runs the **unmodified**
`consul-go-tests` suite through a dumb HTTP recording proxy against upstream
Consul **2.1.1** and batata, under both ACL profiles, then diffs the captured
wire offline with a Consul-specific normalization profile.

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

## Layout

```text
compat/consul/sdk-diff/
├── README.md
├── proxy/                  # minimal HTTP 8500 recorder (single plane)
│   ├── go.mod
│   └── main.go
└── scripts/
    ├── build_images.sh
    ├── gen_compose.py      # per (combo, acl) compose: consul + proxy + runner
    ├── run_ab.sh           # 4 runs, offline diff, summary
    └── analyze.py          # Consul normalization profile + verdicts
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
| host ports | 19220–19223 | 19120–19123 | 19048–19051, 18848–18855, 18948/18949 |
| images | `batata-consul-diff-proxy:local` + shared `batata-compat:local`, `batata-sdk-ab-consul-go:local` | runner + batata | nacos images |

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

Verdicts match the Nacos analyzer: `RAW_EQUAL` / `SEMANTIC_EQUAL` (normalized
matches), `COUNT_MORE` / `COUNT_LESS` (same payload, different frequency),
`MISMATCH` (same field shape, different values), `BASELINE_ONLY` / `COMBO_ONLY`
(shape-only differences needing review).

Because `consul-go-tests` was authored against batata's simplified semantics
(see `../sdk-ab/README.md`), wire differences must be triaged with the
behaviour A/B report; a wire `COMBO_ONLY` is not automatically a defect.
