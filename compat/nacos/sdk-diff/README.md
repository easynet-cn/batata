# Nacos SDK ↔ upstream differential harness (`sdk-diff`)

Advisory A/B harness that drives a **fixed, curated set of official Nacos Java
SDK calls** through a recording proxy against two registries:

- **baseline** — upstream `docker.io/nacos/nacos-server:v3.3.1` (latest 3.3.x,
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

The driver prints `SCENARIO|<name>|<PASS|FAIL>|<detail>` and exits non-zero if
any scenario fails. A scenario failure still produces captures; the A/B runner
records it but the process is advisory.

Deterministic checks (`config-read-missing`, `config-publish-read`,
`naming-register-list`, `naming-deregister`) are real assertions. The two push
scenarios (`config-listener`, `naming-subscribe`) drive the gRPC push path and
report `callbackFired` / `pushFired` as **evidence** rather than gating on
delivery: push timing through the proxy is nondeterministic on upstream, and
the analyzer still captures every listen/subscribe exchange for wire diffing.
The idle scenario (`connection-idle-healthcheck`) is evidence-only too: it
holds the connection open past the SDK's 5s `connectionKeepAlive` so the
`HealthCheckRequest` heartbeat appears on the wire on both sides.

## Layout

- `proxy/` — trimmed recording proxy (Nacos HTTP `8848` + SDK gRPC `9848`).
- `scenarios/` — Java driver using `nacos-client` and `nacos-maintainer-client` 3.3.1 public APIs.
- `scripts/` — image builder, compose generator, A/B driver, offline analyzer.
- Generated compose files are written under the run directory.
- Runtime: `<repo>/data/compat-sdk-diff/<run>/<side>/` (git-ignored).
- Reports: `<repo>/reports/compat-sdk-diff/<run>/` (git-ignored).

## Running

```bash
# one-time: build the recording proxy and the scenario runner images
bash compat/nacos/sdk-diff/scripts/build_images.sh

# full A/B (baseline 3.3.1 vs batata) with a stable run id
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

## Gate policy

Advisory only. A `MISMATCH` or `INCOMPLETE` **does not fail** any gate. The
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
