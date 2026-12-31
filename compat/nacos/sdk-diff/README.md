# Nacos SDK ↔ upstream differential harness (`sdk-diff`)

Advisory A/B harness that drives a **fixed, curated set of official Nacos Java
SDK calls** through a recording proxy against two registries:

- **baseline** — upstream `docker.io/nacos/nacos-server:v3.3.2` (latest 3.3.x,
  pinned by tag; override with `BASELINE_IMAGE` to move within 3.3.x)
- **batata** — this repo's `batata-compat:local`, standalone + embedded RocksDB

Both registries receive the **same inputs** behind the **same proxy**. The
proxy records raw HTTP (8848) and SDK gRPC (9848) traffic as JSONL. An offline
analyzer decodes, normalizes only provably dynamic fields, and writes a
field-level response diff.

This harness is **report-only (advisory)**: analyzer verdicts never change a
scenario's PASS/FAIL and are not part of `scripts/regression.sh --full`. It
exists to find deep protocol divergence that functional assertions miss — the
same idea as [`compat/nacos/yudao/`](../yudao/README.md), but driven by the SDK
suites rather than a real business application.

## Directory convention

Per [`compat/README.md`](../../README.md), the first-level directory is the
protocol and the second is the harness/client. This harness therefore lives at
`compat/nacos/sdk-diff/`; the planned peers are `compat/consul/sdk-diff/` and
`compat/apollo/sdk-diff/`. Runtime data and reports use the `compat-sdk-diff`
output prefix so source-tree moves do not break historical evidence.

## Why a separate harness

| Layer | What it proves | Blind spot it leaves |
|---|---|---|
| Rust `wire_contract_test` | DTO field contracts | real SDK connection/retry/long-poll behaviour |
| `sdk-tests/nacos-*` suites | SDK operations succeed | extra/missing fields, default and status drift |
| `sdk-tests/java-protocol-tests` | wire details SDK APIs cannot express | no upstream oracle |
| **`compat/nacos/sdk-diff/`** | **SDK-visible protocol face matches upstream** | advisory until a stable baseline is earned |

## Method

1. **Sequential A/B, never dual-send.** Writes have side effects; each side is
   a fresh stack with unique volumes. The scenario driver is identical, only
   the registry behind the proxy differs.
2. **Proxy is a dumb recorder.** It forwards bytes and writes raw JSONL — no
   JSON decode, no field extraction, no redaction, no schema assumptions. All
   interpretation lives in `scripts/analyze.py` so reports can be re-derived
   without re-running containers.
3. **Curated, deterministic inputs.** Fixed `dataId` / `group` / service names
   and fixed content. The suites' random names and wall-clock timestamps are
   deliberately avoided in this first pass to keep the diff readable.
4. **Tight normalization.** Only `requestId`, `connectionId`, `clientIp`,
   `lastRefTime`, `ts`, `timestamp`, `lastModified`, `seq` are normalized.
   Semantic fields (`abilityTable`, `md5`, `content`, `hosts`, `instanceId`)
   are never normalized away — those are exactly what this harness is for.
5. **Multiset fingerprint matching.** Responses are matched per exchange by
   normalized fingerprint, so a different number of health probes or config
   polls does not create false mismatches.
6. **Capture health is a first-class verdict.** An empty plane or any upstream
   dial error marks `CAPTURE_HEALTH=INCOMPLETE`; absence of records is not
   proof of parity.
7. **Persisted terminal-state plane.** After the SDK scenarios, the runner
   probes each registry *directly* (bypassing proxy and SDK cache), restarts
   the registry, and probes it again. `state_diff.py` emits a **zero-filter**
   raw field-level diff of everything the server actually persisted, so
   wire-green defects in stored metadata (`id`, `srcUser`, `srcIp`, history
   rows, config tags) are recorded rather than normalized away.

## Curated scenarios (official SDK public APIs only)

| # | Scenario | SDK API | Planes exercised |
|---|---|---|---|
| 1 | `config-read-missing` | `ConfigService.getConfig` on an unknown dataId | HTTP + gRPC |
| 2 | `config-publish-read` | `ConfigService.publishConfig` → `getConfig` | HTTP + gRPC |
| 3 | `config-listener` | `ConfigService.addListener` → `publishConfig` → callback | gRPC push |
| 4 | `naming-register-list` | `NamingService.registerInstance` → `getAllInstances` | gRPC |
| 5 | `naming-subscribe` | `NamingService.subscribe` → `registerInstance` → callback | gRPC push |
| 6 | `naming-deregister` | `NamingService.deregisterInstance` → `getAllInstances` | gRPC |
| 7 | `connection-idle-healthcheck` | idle wait > SDK `connectionKeepAlive` (5s) | gRPC |
| 8 | `config-beta-admin` | maintainer `publishConfig` → `publishBetaConfig` → `queryBeta` → `stopBeta` → `queryBeta` | HTTP |
| 9 | `config-state-metadata` | admin HTTP v3 `publish`/`update`/`delete` with `username` + `X-Real-IP` + tags/desc | HTTP |
| 10 | `config-cas-publish` | maintainer `publishConfig(..., casMd5)` success, then stale-md5 rejection | HTTP |
| 11 | `config-clone-result` | maintainer `cloneConfigWithResult` empty-selection failure (100006) + single-config clone | HTTP |

Scenarios 10 and 11 exercise the two `ConfigMaintainerService` APIs added in
3.3.2: the `casMd5` overload (sends the `casMd5` header and turns a CAS
conflict into `NacosException`) and `cloneConfigWithResult` (preserves the
Admin API business code/message/data instead of collapsing a business failure
into a generic exception).

The driver prints `SCENARIO|<name>|<PASS|FAIL>|<detail>` and exits non-zero if
any scenario fails. A scenario failure still produces captures; the A/B runner
records it but the process is advisory.

Deterministic checks (`config-read-missing`, `config-publish-read`,
`naming-register-list`, `naming-deregister`, `config-beta-admin`,
`config-state-metadata`, `config-cas-publish`, `config-clone-result`) are real
assertions. The two push
scenarios (`config-listener`, `naming-subscribe`) drive the gRPC push path and
report `callbackFired` / `pushFired` as **evidence** rather than gating on
delivery: push timing through the proxy is nondeterministic on upstream, and
the analyzer still captures every listen/subscribe exchange for wire diffing.
The idle scenario (`connection-idle-healthcheck`) is evidence-only too: it
holds the connection open past the SDK's 5s `connectionKeepAlive` so the
`HealthCheckRequest` heartbeat appears on the wire on both sides.

## Layout

- `proxy/` — trimmed recording proxy (Nacos HTTP `8848` + SDK gRPC `9848`).
- `scenarios/` — Java driver using `nacos-client` and `nacos-maintainer-client` 3.3.2 public APIs.
- `scripts/` — image builder, compose generator, A/B driver, offline analyzer.
- Generated compose files are written under the run directory.
- Runtime: `<repo>/data/compat-sdk-diff/<run>/<side>/` (git-ignored).
- Reports: `<repo>/reports/compat-sdk-diff/<run>/` (git-ignored).

## Running

```bash
# one-time: build the recording proxy and the scenario runner images
bash compat/nacos/sdk-diff/scripts/build_images.sh

# full A/B (baseline 3.3.2 vs batata) with a stable run id
bash compat/nacos/sdk-diff/scripts/run_ab.sh 20261215-090000

# or let the runner stamp the id
bash compat/nacos/sdk-diff/scripts/run_ab.sh
```

Result files under `reports/compat-sdk-diff/<run>/`:

- `baseline/captures/*.jsonl`, `batata/captures/*.jsonl` — raw evidence
- `batata/decoded/*.jsonl` — decoded + redacted
- `batata/response-diff.tsv` / `.jsonl` — field-level verdicts
- `batata/response-diff-summary.txt` — verdict counts
- `batata/latency-summary.tsv` — advisory per-exchange latency percentiles
- `batata/capture-health.txt` — proxy error / plane coverage
- `<side>/state/{pre,post}.json` — raw persisted-state snapshots (direct registry, before/after restart)
- `<side>/state/{probe-pre,probe-post}.log` — probe health (`STATE_HEALTH`, entity counts, errors)
- `batata/state/state-diff.tsv` / `.jsonl` — **zero-filter** field-level persisted-state diff
- `batata/state/aligned-{baseline,combo}.jsonl` — natural-key aligned record view for offline re-derivation
- `batata/state/state-restart-diff.tsv` — post-restart A/B persisted-state diff
- `batata/state/state-diff-summary.txt` — `STATE_HEALTH`, restart consistency, per-field counts and triage labels
- `state-analyzer.txt` — analyzer headline included in `summary.txt`

Pairing is per plane and per gRPC stream, request-defined, and compatible with
shared `ErrorResponse` branches. `COUNT_MORE` / `COUNT_LESS` report same-payload
cardinality deltas; `MISMATCH` compares the same field shape with different
values; `BASELINE_ONLY` / `COMBO_ONLY` are shape-only one-sided differences.
Latency is diagnostic only and never affects a verdict.
- `summary.txt` — scenario results + advisory diff headline

## Why gray release went undetected (and how it is closed)

The original 7 scenarios only exercised formal config read/publish/listen and
naming, all through `ConfigService` / `NamingService`. None of them called the
beta/tag branches of `POST /v3/admin/cs/config`, `POST/GET/DELETE
/v3/admin/cs/config/gray`, or `GET/DELETE /v3/admin/cs/config/beta`, so the
gray response DTOs, validation order, CAS/max-count errors and gray persistence
never crossed the proxy. On top of that the harness is report-only and is not a
stage in `scripts/regression.sh --full`, so shape drift could not fail a build.

The gap is now covered at two levels:

- `config-beta-admin` above drives the beta admin lifecycle through the
  official `nacos-maintainer-client` 3.3.1 APIs (HTTP plane), so the analyzer
  field-diffs `ConfigGrayInfo` and the beta branch against upstream.
- 3.3.1 has **no** official SDK wrapper for grayName/tag administration or for
  reading a tag-matched config (`ConfigMaintainerService` only exposes
  `publishBetaConfig` / `queryBeta` / `stopBeta`; `ConfigService` has no tag
  option). Those wire contracts are therefore pinned by the raw-HTTP port of
  upstream `ConfigGrayAdminApiOpenApiITCase` / `ConfigOpenApiITCase` in
  `sdk-tests/java-protocol-tests/.../NacosConfigGrayProtocolTest.java`, which
  asserts status codes, error codes/messages, field presence and CAS/max-count
  behavior directly.

## Persisted terminal-state comparison

`scripts/state_probe.py` reads each registry's v3 admin persisted view directly
(`/v3/admin/core/namespace/list`, `/v3/admin/cs/config/list` + detail,
`/v3/admin/cs/history/list` + detail, `/v3/admin/cs/config/beta`,
`/v3/admin/ns/service/list`, `/v3/admin/ns/instance/list`). These endpoints
query the backing store (MySQL/Derby/RocksDB) rather than the SDK-facing cache,
and the probe never touches the recording proxy, so wire captures stay clean.

The config/history/gray comparison universe is scoped to scenario-owned
dataIds (`--config-prefix sdkdiff-`, default) because upstream 3.3.1 ships
~2,000 built-in `nacos_internal` / `agentspec__enc.*` seed configs that batata
does not preload. Skipped rows are counted in `STATE_HEALTH.scope`
(`skipped_configs`, `skipped_samples`) rather than silently ignored; pass an
empty prefix to compare every config on both sides. The `public` namespace is
translated to an empty `namespaceId` only in admin detail/history requests
(upstream stores the public tenant as `""`), never in the recorded snapshot.

`scripts/state_diff.py` aligns entities by **business natural keys**
(`tenant@@group@@dataId`, history operation sequence, namespace, service +
instance identity) rather than auto-increment row ids or array positions. It
then emits **every** differing field verbatim — `id`, `srcUser`, `srcIp`,
`content`, `md5`, `configTags`, `appName`, `desc`, `type`, `extInfo`,
timestamps, one-sided fields and one-sided entities. Nothing is whitelisted or
normalized away at collection or diff time. `state-diff-summary.txt` only
*labels* rows (`EXPECTED_SCHEMA_SKEW` vs `DEFECT_CANDIDATE`) so timestamps,
id-allocation differences and upstream seed-data counts do not bury genuine
semantic defects, while every row remains in `state-diff.tsv` /
`state-diff.jsonl`.

Restart consistency is checked on each side before the A/B comparison:
`pre.json` is captured, the registry container is restarted, `post.json` is
captured, and all persisted entities must be identical
(`RESTART_CONSISTENCY_BASELINE/COMBO=OK`). Runtime-only naming projections
(`services`, `instances`) are excluded from restart consistency because
ephemeral SDK registrations are intentionally memory-only; they are still
diffed A/B like everything else. `STATE_HEALTH=INCOMPLETE` if either probe
errors, returns too few configs, or fails restart consistency — an empty or
broken snapshot is never proof of parity.

The `config-state-metadata` scenario deliberately sets `username` and
`X-Real-IP` on admin HTTP publish/update/delete. Upstream resolves `srcUser`
from the `username` parameter (auth off) and `srcIp` via `WebUtils.getRemoteIp`
which honours `X-Forwarded-For` first, then `X-Real-IP`; these values, numeric
`config_info.id` and I/U/D history rows are exactly the kind of persisted
metadata that wire-level SDK diffs can miss. The recording proxy's `Director`
suppresses Go `ReverseProxy`'s default `X-Forwarded-For` injection when the
client did not send one, so `X-Real-IP` reaches the registry unchanged instead
of being masked by the proxy's own peer IP.

The proxy also maintains one upstream gRPC `*grpc.ClientConn` per inbound
client `ip:port` (`clientKey`). Nacos SDKs open one gRPC channel per
`RpcClient` (naming and config are distinct channels); sharing a single
upstream connection multiplexed them onto one registry TCP connection,
collapsing their server-side `connection_id` and mis-routing
`ConfigChangeNotifyRequest` to the naming bi-stream, where the Java SDK has
no handler (`Fail to process server request, ackId->1`). Per-client upstream
connections keep the dumb recorder transport-transparent.

## Source-verified residual differences (advisory)

`state_diff.py` classifies report-layer labels only (evidence rows in
`state-diff.tsv` / `state-diff.jsonl` are never filtered). Label matching uses
lowercase leaf names and treats nested JSON key-order-only differences as
`EXPECTED_SCHEMA_SKEW`; everything else stays `DEFECT_CANDIDATE`. Each category
below was checked against the upstream Nacos 3.3.1 source, not against the UI:

| Difference | Upstream source evidence | Label |
| --- | --- | --- |
| `configs.basic.id`, `history.basic.id` / `detail.id` | `ConfigBasicInfo#id` Javadoc: actual storage identity; Derby `config_info.id` uses a Snowflake-style 19-digit ID and `his_config_info.id` auto-increments. RocksDB now persists a stable monotonic numeric `config_info.id` in `CF_CONFIG_ID` and history IDs are unique, but the concrete values differ between independent installations / allocation schemes, so only the numeric values (not the presence of a stable identity) are schema skew. | `EXPECTED_SCHEMA_SKEW` (numeric value differs; functional ID compatibility implemented) |
| `history.basic.createTime` / `detail.createTime` | Derby `derby-schema.sql`: `his_config_info.gmt_create TIMESTAMP NOT NULL DEFAULT '2010-05-05 00:00:00.000'`; `EmbeddedHistoryConfigInfoPersistServiceImpl#insertConfigHistoryAtomic` never supplies `gmt_create`, so upstream persists that constant (`1272988800000`) on every history row. | `EXPECTED_SCHEMA_SKEW` |
| `configs.basic.createTime` / `modifyTime` | `ConfigRowMapperInjector.ConfigInfoBaseRowMapper` does not set `createTime`; `ResponseUtil.transferToConfigBasicInfo` copies `ConfigInfo` defaults (`0`). Both servers emit real timestamps in `detail`. | `EXPECTED_SCHEMA_SKEW` |
| `history.basic.opType` / `detail.opType` | Derby `his_config_info.op_type CHAR(10)` right-pads values (`"I         "`); batata emits trimmed `"I"`. | `EXPECTED_SCHEMA_SKEW` |
| `history.detail.extInfo`, `grayRule` | Identical JSON objects/values with different key order (including nested escaped `gray_rule`). No semantic difference. | `EXPECTED_SCHEMA_SKEW` (canonical JSON comparison) |
| `namespaces.configCount` | Upstream 3.3.1 Docker image bootstraps built-in config and AI resource assets (`nacos.ai.*`, `nacos_internal`, `agentspec__enc.*`); the count grows during startup (observed 613 shortly after boot, ~2,271 at steady state). State probes scope formal configs to `--config-prefix sdkdiff-`, so `configCount` reflects upstream-only seed data. Batata reports its actual row count; the count is never fabricated to match upstream. | `EXPECTED_SCHEMA_SKEW` |
| `instances.*` (`ENTITY_ONLY_BASELINE`) | Two ephemeral SDK subscription instances created only on upstream in one scenario; naming registrations are runtime/memory-only and excluded from restart consistency. | `DEFECT_CANDIDATE` (runtime-only) |

Server defects that **were** found and fixed by this comparison (all now
eliminated from the diff, with route-level regression tests guarding them):

- RocksDB/embedded configs emitted numeric `id: "0"` and `config_find_by_ids`
  returned an empty list, breaking `export2?ids=`, `DELETE .../batch?ids=`
  and `clone.cfgId`. Fixed by adding the reversible, Raft-deterministic
  `CF_CONFIG_ID` numeric ID index (atomic with publish/delete, backfilled on
  startup and snapshot install).
- `srcUser` was empty on config publish/update/delete/history when auth was
  disabled; upstream `RequestUtil.getSrcUserName` falls back to the `username`
  parameter. Fixed via `batata-config::api::request_identity`.
- `srcIp` used actix `realip_remote_addr()` and ignored `X-Real-IP`;
  upstream `WebUtils.getRemoteIp` checks `X-Forwarded-For` first segment, then
  `X-Real-IP`, then peer address. Fixed in the same module.
- Update history `extInfo` stored new config metadata instead of the **old**
  config metadata plus the new operation's `srcIp` / `srcUser` / `changeMessage`
  (`EmbeddedConfigInfoPersistServiceImpl#updateConfigInfo`).
- Default namespace `namespaceShowName` / `namespaceDesc` were `"Public"` /
  `"Public"` instead of upstream `"public"` / `"Default Namespace"`
  (`NamespaceOperationService`).
- History list `md5` was populated; upstream `ConfigRowMapperInjector.HISTORY_LIST_ROW_MAPPER` never maps `md5` (only the detail mapper does). Server DTO now emits JSON `null` in list and the hash in detail; maintainer-client accepts either.
- `encryptedDataKey` was emitted as JSON `null` on formal config details;
  upstream `ConfigControllerV3#publishConfig` stores `EncryptionHandler`'s
  empty string (`""`) for `config_info` while `config_info_gray.encrypted_data_key`
  defaults to SQL NULL (`null` for gray details). Server DTO now uses
  `Option<String>` to preserve that distinction.
- `SubscribeServiceRequestHandler` omitted the upstream delayed snapshot push
  for a new subscription (`NamingSubscriberServiceV2Impl.onEvent` /
  `ServiceSubscribedEvent` → `PushDelayTask(service, pushTaskDelay, clientId)`,
  `PushConstants.DEFAULT_PUSH_TASK_DELAY = 500ms`). Batata now schedules the
  same 500ms delayed `NotifySubscriberRequest` and skips it if the connection
  unsubscribed before delivery, so naming push counts converge (4 vs 4).
- `NotifySubscriberRequest` emitted `namespace` / `serviceName` / `groupName`;
  upstream `buildNotifySubscriberRequest(ServiceInfo)` populates only
  `serviceInfo`, so those fields are now omitted on the wire.
  `ConfigQueryResponse.tag` is omitted when `None`, matching upstream
  Jackson `NON_NULL` serialization.

Final convergence run `20261230-state-v12` (baseline Nacos 3.3.1 vs batata
built from the fixed source):

- Scenarios: 9/9 PASS on both sides; `CAPTURE_HEALTH=OK`; batata
  `config-listener` now reports `callbackFired=true content=v2` (the proxy
  connection-folding fix delivers `ConfigChangeNotifyRequest` to the config
  gRPC channel, where the SDK acks it).
- State plane: `STATE_HEALTH=OK`, `RESTART_CONSISTENCY_BASELINE=OK`,
  `RESTART_CONSISTENCY_COMBO=OK` (0 persisted diff rows on both sides),
  persisted counts equal (`namespaces=1, configs=2, history=10, gray_beta=4,
  services=4, instances=4`), `RAW_EQUAL=346`, `FIELD_DIFF=98`,
  `DEFECT_CANDIDATE=2`, `EXPECTED_SCHEMA_SKEW=98`.
  The 2 remaining `DEFECT_CANDIDATE` rows are the baseline-only ephemeral
  subscription instances (runtime-only naming, never persisted across restart);
  zero persisted-state semantic differences remain.
- Wire plane: `RAW_EQUAL=39`, `MISMATCH=3`, `COUNT_MORE=2`, `COUNT_LESS=2`,
  `BASELINE_ONLY=11`, `COMBO_ONLY=11`. `NotifySubscriberRequest` push count
  and payloads now match 4 vs 4; remaining count/shape differences are driven
  by upstream's asynchronous config cache dump (extra 500/query/listen rounds
  and no `ConfigChangeNotifyRequest` on baseline) and sequential-run wall
  clock (2 dynamic `createTime` values, `HealthCheckRequest` 5 vs 4 over
  20.8s vs 17.1s run duration).

Follow-up convergence run `20261230-state-v13` after adding stable numeric
config IDs to the RocksDB-backed backends (`CF_CONFIG_ID`): 9/9 PASS on both
sides, `callbackFired=true content=v2`, `STATE_HEALTH=OK`, restart consistency
`OK` on both sides, persisted `configs.basic.id` / `detail.id` now non-zero
(`1`, `2`) and identical before/after restart, `RAW_EQUAL=346`,
`FIELD_DIFF=98` (all `EXPECTED_SCHEMA_SKEW`), `DEFECT_CANDIDATE=2`
(baseline-only runtime instances), wire `RAW_EQUAL=39` / `MISMATCH=3`.
The `id` diffs remain `EXPECTED_SCHEMA_SKEW` only because upstream allocates
Snowflake-style 19-digit values while batata uses a monotonic sequence; the
functional numeric identity contract (`export2?ids=`, `DELETE .../batch?ids=`,
`clone.cfgId`, `config_find_by_ids`) is now implemented on every backend.

## Gate policy

Advisory only. A `MISMATCH`, `FIELD_DIFF`, or `INCOMPLETE` **does not fail** any gate. The
intended progression is:

1. collect several runs and classify one-sided shapes as expected version skew
   or genuine defects;
2. freeze a dynamic-field allow-list and a known-difference allow-list;
3. only then consider promoting high-confidence categories to a blocker — and
   never without a pinned upstream source reference, as the yudao harness does.

Gray parity is additionally guarded by blocking gates outside this advisory
harness: `cargo test -p batata-config --lib` (contract/validation vectors),
`crates/batata-persistence` (CAS/history), and `scripts/regression.sh --full`
which runs `sdk-tests/java-protocol-tests` (`java-protocol`) including
`NacosConfigGrayProtocolTest`.

## Known constraints

- Nacos 3.3.x moved Admin/Console/Client API planes and enables auth by
  default; the baseline compose disables auth and enables the v2 admin
  compatibility switch so the two sides are directly comparable.
- Server-to-server gRPC (9849) is out of scope, matching the yudao harness.
- Upstream's sub-second config read staleness is a property of the baseline;
  the driver uses bounded waits and records which poll succeeded.
- The Java SDK 3.x calls config/naming almost entirely over gRPC, so the
  `nacos-http` plane is usually empty in a curated run. `CAPTURE_HEALTH`
  checks the `sdk-grpc` plane; an empty HTTP plane is expected here, not an
  error.

## First-run findings (advisory, 2026-12-15)

Validation run `20261215-elab` completed both sides and produced a probe with
no proxy errors (`CAPTURE_HEALTH=OK`, 46 baseline / 43 batata gRPC records,
`MISMATCH=0`). It surfaced wire-level differences that functional SDK tests do
not assert, each recorded as one-sided shapes for review:

- `ConfigQueryResponse`: upstream returns a `beta` field; batata emits `isBeta`.
  Upstream's "config data not exist" response omits `content` / `md5` etc.;
  batata returns them as empty strings.
- `SubscribeServiceResponse.serviceInfo.allIps`: upstream keeps `false` on
  fresh subscribe; batata flips to `true` when instances are present — the same
  shape divergence the yudao harness recorded.

These are **not** gating failures. They are candidates for a future
`docs/compat/` contract decision. Two baseline timing quirks were observed and
the driver was hardened accordingly: the sub-second stale read (fixed with a
bounded poll in `config-publish-read`) and nondeterministic push delivery
through the proxy (the two push scenarios now report delivery as evidence).

Validation run `20261231-332-final` against upstream `v3.3.2` and batata
completed **11/11 PASS on both sides** (`STATE_HEALTH=OK`,
`RESTART_CONSISTENCY=OK`), including the two 3.3.2 API scenarios. The initial
run exposed a real contract gap: batata's empty-selection clone answered
HTTP 400 with a string `data`, making `cloneConfigWithResult` throw, whereas
upstream `ConfigCloneService` answers HTTP 200 with `code=100006` and
`data={"succCount":0}`. Both `/v3/admin/cs/config/clone` and
`/v3/console/cs/config/clone` were aligned to the upstream shape; the analyzer's
remaining `MISMATCH` rows are JSON field-order and admin GET detail-shape
differences, not behavioral divergence.
