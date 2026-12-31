# Development

## Build Commands

```bash
# Build all crates
cargo build

# Build server only (faster)
cargo build -p batata-server

# Release build (optimized)
cargo build --release -p batata-server

# Run tests (all crates)
cargo test --workspace

# Run specific crate tests
cargo test -p batata-server

# Run benchmarks
cargo bench -p batata-server

# Format code
cargo fmt --all

# Lint with Clippy
cargo clippy --workspace

# Generate documentation
cargo doc --workspace --open
```

## Regression gate discipline

```bash
./scripts/regression.sh                     # quick pre-commit gate
./scripts/regression.sh --plugin=consul     # scoped pre-commit gate (consul|apollo|nacos)
./scripts/regression.sh --full              # authoritative release gate (~80 min)
./scripts/regression.sh --only <stage>      # single stage
```

`--plugin=<name>` selects only that plugin's unit crates, live-server
integration suites, and matrix SDK suites, and anchors the matrix result-status
gate to the same filtered suite subset (`scripts/test.sh sdk --matrix
--suites=...`). It is a fast local check, **not** a substitute for `--full`.

When any gate goes red, **stop and diagnose before rerunning**:

1. Classify the blockers into independent problems; derived entries (combination
   names, result-status summaries) are not separate defects.
2. Find the root cause in code or test scaffolding and confirm whether it is a
   real race or a harness/teardown artifact.
3. Apply the fix and reproduce it with a targeted high-frequency test or the
   affected matrix combination only.
4. Only then run `--full` to certify the complete tree.

Rerunning `--full` on unchanged code does not verify a fix. Even if it happens
to pass, that only samples timing jitter and can mask a reproducible race.

### Date/time compatibility

Date/time handling uses the `time` crate. `batata_common::datetime` keeps the
historical wire and persistence shapes: naive datetimes serialize as
`YYYY-MM-DDTHH:MM:SS[.fraction]`, and UTC instants use RFC 3339 with an explicit
`+00:00` offset (or `Z` where the endpoint expects it). SeaORM is configured
with `with-time` and without `with-chrono`; entity fields use `TimeDateTime`
plus the shared serde adapter. Keep these helpers when changing embedded JSON
persistence or Apollo/Consul timestamp strings. `sea-orm-migration` still pulls
`chrono` transitively because it enables SeaORM's default features upstream.

## Multi-Platform Build & Release

batata publishes prebuilt binaries through GitHub Actions. Pushing a tag of the
form `vX.Y.Z` triggers `.github/workflows/release.yml`, which cross-builds
`batata-server` for every supported platform below and uploads one tarball per
platform to the GitHub Release. The console UI is built once from
`easynet-cn/batata-ui` and bundled into every tarball. It tracks `main` by
default; set the `BATATA_UI_REF` repository variable to pin an incompatible UI
change to a specific commit or tag.

### Supported targets

| Target | Rust target | Notes |
| --- | --- | --- |
| Linux x86_64 (glibc) | `x86_64-unknown-linux-gnu` | built natively on `ubuntu-24.04` |
| Linux ARM64 (glibc) | `aarch64-unknown-linux-gnu` | built natively on `ubuntu-24.04-arm` |
| Linux x86_64 (musl) | `x86_64-unknown-linux-musl` | static binary via `cargo-zigbuild` |
| Linux ARM64 (musl) | `aarch64-unknown-linux-musl` | static binary via `cargo-zigbuild` |
| macOS ARM64 | `aarch64-apple-darwin` | built natively on `macos-14` |
| macOS x86_64 | `x86_64-apple-darwin` | built natively on `macos-13` |
| Windows x86_64 | `x86_64-pc-windows-msvc` | built natively on `windows-latest` (MSVC) |

ARM (aarch64) systems — including Apple Silicon, AWS Graviton, and domestic
ARM servers (FeiTeng/Kunpeng) — are fully supported. The only native
dependency is RocksDB (C++); it builds cleanly on all of the above targets.

### Build features and runtime switches

Release binaries are built once per platform with `--features full`. This
compiles in the optional `consul`, `apollo` and `http-tracing` capabilities;
`http-tracing` covers both HTTP access logging and OpenTelemetry export.
Consul/Apollo and tracing are then enabled or disabled at startup through
`conf/application.yml`:

| Capability | Configuration key | Default |
| --- | --- | --- |
| Consul compatibility | `batata.plugin.consul.enabled` | `false` |
| Apollo compatibility | `batata.plugin.apollo.enabled` | `false` |
| HTTP access log | `batata.server.http.access_log.enabled` | `false` |
| OpenTelemetry export | `batata.otel.enabled` | `false` |

These are startup switches: change the configuration and restart the server.
No rebuild and no separate release artifact is needed to enable or disable
any of them.

The remaining Cargo features (`pprof`, `tokio-console`, and source-build-only
combinations such as `--no-default-features`) are retained for development and
diagnostics, but are not release dimensions. The PR-only workflow
`.github/workflows/ci.yml` runs `cargo check -p batata-server --features full`
on `ubuntu-24.04` so the release feature set is checked on every PR.

### Artifact layout

Each release asset is named `batata-server-<version>-<target>.tar.gz`
and follows the Nacos distribution layout:

```
batata-server-<version>-<target>/
├── bin/
│   ├── batata-server            # batata-server.exe on Windows
│   ├── startup.sh / shutdown.sh # Linux / macOS
│   └── startup.cmd / shutdown.cmd # Windows
├── conf/                        # application.yml and other config files
├── console-ui/                  # built batata-ui SPA (served on 8081)
├── README.md / README_CN.md
├── LICENSE
├── logs/                        # created on first start
└── data/                        # created on first start (embedded RocksDB)
```

The scripts are maintained in `dist/bin/` and are intentionally separate from
the repository's development-only `scripts/` directory. They anchor
`batata.home`, `batata.console.ui.dir`, data and logs to the package root and
use a PID file for shutdown; no process-name lookup is performed. Only
standalone mode is supported by the release package — cluster deployments build
from source and use `deploy/k8s/` or `deploy/compose/`.

Extract and run:

```bash
tar -xzf batata-server-v1.2.3-linux-arm64-gnu.tar.gz
cd batata-server-v1.2.3-linux-arm64-gnu
./bin/startup.sh      # standalone + embedded; reads ./conf/application.yml
./bin/shutdown.sh
```

The version printed by `--version` is the crate version (currently `1.0.2`);
the tag is only reflected in the artifact/Release filename.

## Publishing SDK crates

Four crates are published to crates.io: `batata-api`, `batata-client`,
`batata-maintainer-client` and `batata-consul-client`. Every other workspace
crate sets `publish = false`. All four were first released at `1.0.0`; the
latest published patch is `1.0.1`, and the workspace is now at `1.0.2` (not yet
published to crates.io). The first three take their version from `[workspace.package]
version` in the root `Cargo.toml` and are linked by `^1.0.2` dependencies, so
they move together.
`batata-consul-client` declares `version = "1.0.2"` in its own manifest: it has
no inbound workspace dependencies and must be able to publish patch releases
without bumping the version of all 25 workspace members. When the root version
changes, update that crate separately. Do not add it to
`[workspace.dependencies]`; an unused entry triggers Cargo's
`unused_dependencies` lint. `batata-api` and `batata-client` carry an explicit
`version` in `[workspace.dependencies]` so their packaged manifests resolve
from crates.io. Each published crate ships its own `README.md`, `LICENSE` and
`CHANGELOG.md`; `batata-client` also ships `README_CN.md` and two compilable
examples, and `batata-consul-client` ships `README_CN.md` plus one example.

All four SDK crates declare `rust-version = "1.89"`. The workspace is edition
2024 and uses let chains, which stabilized in Rust 1.88 and are only available
in the 2024 edition, so the edition-2024 floor of 1.85 is not sufficient. The
SDK floor is 1.89 because `batata-client` depends on `uuid` 1.29 at runtime,
whose MSRV is 1.89 (`uuid` >= 1.27 all require 1.89). `batata-consul-client`
has no `batata-*` dependencies and its own closure only reaches 1.88 (through
`icu_provider` 2.4.0), but it declares 1.89 so the SDK line keeps one MSRV.
Verify before publishing with
`cargo +1.89 check -p batata-api -p batata-client -p batata-maintainer-client -p batata-consul-client`.
Keep this in sync with the SDK MSRV badge in the root READMEs and the SDK
`Requirements` sections.

`batata-server` is built with the current stable Rust toolchain, not the SDK
MSRV. `Containerfile` and `compat/nacos/yudao/Containerfile` both default to
`rust:1.101.0-bookworm` via `ARG RUST_IMAGE`, matching the host toolchain used
by CI (`dtolnay/rust-toolchain@stable`). Server-only dependencies such as `kube`
5.x and `sea-orm` 2.x require newer Rust than 1.89, so they are not part of
the published SDK MSRV guarantee. Bump the container builder tag when stable
advances; do not lower it to 1.89.

A Rust release and the matching Docker Official Image are published days apart,
so confirm the tag is pullable before bumping the default:

```bash
podman pull "rust:$(rustc --version | cut -d' ' -f2)-bookworm"
```

Until that succeeds, keep the previous tag as the default and reach the new one
only through `--build-arg RUST_IMAGE`. Pinning ahead of publication is not
harmless: `1.101.0` was pinned on 2026-12-26 while `library/rust` pushed that
tag on 2026-12-28/29 UTC, so every `podman build` in that window died at `FROM`
with "unable to pull image".

A registry mirror can lag behind Docker Hub as well. Override the builder
without editing the Containerfile; `APT_MIRROR` can likewise point at a
reachable Debian mirror (use `http://`, since the runtime slim stage has no CA
certificates until apt installs them):

```bash
podman build \
  --build-arg RUST_IMAGE=rust:<tag>-bookworm \
  --build-arg APT_MIRROR=http://mirrors.tuna.tsinghua.edu.cn \
  -f Containerfile -t batata:local .
```

`scripts/podman.sh build` and the Podman compose files forward `RUST_IMAGE`,
`APT_MIRROR` and `CARGO_PROFILE_RELEASE_LTO` from the environment. Container
builds default to `CARGO_PROFILE_RELEASE_LTO=thin` (overridable via
`--build-arg`) so linking fits in a 16 GB Podman VM; the workspace profile
itself still uses `fat` LTO. Dependencies are compiled in a separate cached
layer driven only by `Cargo.toml`/`Cargo.lock` and `proto/`, using an explicit
list of workspace crate manifests — keep that list in sync when adding crates.
The runtime image bundles `conf/` and the `batata-ui` SPA from `./console-ui/`,
so copy the built SPA there before building (same convention as the release
tarball). `.containerignore` and `.dockerignore` are kept identical to exclude
`reports/`, `data/` and other non-build directories from the build context.

**Hard rule:** a published crate must not depend on a `publish = false`
workspace crate through a path-only dependency. `cargo package` strips `path`
and requires a version requirement, so such a dependency either fails packaging
outright or resolves to a crate that does not exist on crates.io. `batata-api`
in particular has **no workspace-internal dependencies**; the server-only
MCP/A2A (RAD) gRPC models live in `batata-ai::rad_model`, not in the published
contract crate. `batata-consul-client` likewise has no workspace-internal
dependencies, so it packages and publishes independently of the other three.
`cargo package -p batata-api --allow-dirty` is the pre-publish guard for this
rule: run it before any release step, since the downstream crates cannot be
published until `batata-api` can be packaged.

### Local validation without publishing

`cargo package` resolves registry dependencies even with `--no-verify`, so
`batata-client` cannot be packed until `batata-api` exists on crates.io. Inject
a local patch for the dry run:

```bash
cargo package -p batata-api --allow-dirty
cargo --config 'patch.crates-io.batata-api.path="crates/batata-api"' \
      --config 'patch.crates-io.batata-client.path="crates/batata-client"' \
      package -p batata-client --allow-dirty --no-verify
cargo --config 'patch.crates-io.batata-api.path="crates/batata-api"' \
      --config 'patch.crates-io.batata-client.path="crates/batata-client"' \
      package -p batata-maintainer-client --allow-dirty --no-verify
```

Then extract the `.crate` files into one temporary directory, append
`[patch.crates-io]` entries pointing at the extracted siblings, and run
`cargo check --all-targets` for each. This validates the exact published source
tree without touching crates.io. `batata-consul-client` has no path-only
internal dependencies, so `cargo package -p batata-consul-client` needs none of
those patches.

### TLS verification

`batata-client` and the gRPC server crates (`batata-server`,
`batata-server-common`, `batata-core`) enable tonic's `tls-aws-lc` feature so
rustls always has an unambiguous crypto provider. Workspace builds also enable
`ring` through `ldap3`; without an explicit provider, tonic's
`ClientConfig::builder()` / `ServerConfig::builder()` would panic at runtime.
`batata-api` only ships generated wire types and never builds a TLS channel, so
it keeps `tls-native-roots` alone. Do not drop `tls-aws-lc` when editing the
client or server manifests.

Before publishing, run the TLS transport suite. It generates a throwaway CA,
starts a real TLS gRPC server and an HTTPS server, and checks the success and
failure paths (custom CA, native roots, SNI override, mTLS, plaintext):

```bash
cargo test -p batata-client --test tls_transport_test
cargo test -p batata-maintainer-client --test client_test
```

For a manual server check, enable the SDK listener in `conf/application.yml`
with `batata.remote.server.grpc.sdk.tls.enabled` plus
`batata.remote.server.grpc.tls.cert.path` / `key.path` (and
`mtls.enabled` / `ca.cert.path` for mTLS), then connect with
`ClientConfig::with_tls(...)` or `with_mtls(...)`.

### Release order

1. `cargo login` with a token from `crates.io/settings/tokens` is a manual local
   step; credentials are never committed. No CI job publishes crates: `ci.yml`
   only runs checks and `release.yml` only builds tagged binaries, so publishing
   is always performed locally.
2. Publish in dependency order, waiting for the crates.io index after each
   step: `batata-api` -> `batata-client` -> `batata-maintainer-client`.
   `batata-consul-client` has no internal dependencies and is published
   independently; it does not require any other Batata crate on crates.io.
3. Push the `v1.0.2` tag; `.github/workflows/release.yml` builds the binary
   artifacts. The tag itself does not publish crates. The `1.0.1` wire-contract
   patch was published to crates.io only — it changes no server binary, so no
   tag was created for it. The `1.0.2` server release is tagged from the current
   HEAD; its crates are published separately.
4. Verify from a clean project with `cargo add batata-client@1.0.1` and
   `cargo add batata-consul-client@1.0.1`, then re-run the SDK suites under
   `sdk-tests/` against version dependencies instead of `path` dependencies.
   Keep the in-repo suites on `path` dependencies so the development loop tests
   the working tree rather than the published package.
5. Retire the standalone 0.0.x lines (completed 2026-11-14; see below). This
   must happen **after** step 4: yanking the 0.0.x versions while 1.0.0 is
   still unpublished would leave those crate names with no selectable version.

`batata-client` and `batata-consul-client` 1.0.0 are rewrites of their
standalone `0.0.x` releases; see their READMEs and CHANGELOGs for migration
notes. Published versions cannot be reused, so the metadata, README and
migration notes must be correct before step 2.

### Retiring the standalone 0.0.x lines

Decision: **yank** `batata-client` 0.0.1 / 0.0.2 and `batata-consul-client`
0.0.1 / 0.0.2 from crates.io, and **archive** both standalone repositories
(`easynet-cn/batata-client` and `easynet-cn/batata-consul-client`). These are
manual owner-only actions and are deliberately not automated in CI. Yanking
only blocks new resolutions: existing `Cargo.lock` files keep working, and it
can be undone. Never yank before the corresponding 1.0.0 is published and
verified.

**Status (2026-11-14): completed.** All four 0.0.x versions are
`yanked=true` (verified via the crates.io API and the sparse index), both
1.0.0 releases remain `yanked=false` with `default_version=1.0.0`, the
Archived README banners were pushed to both standalone repositories, and both
repositories are `archived=true` on GitHub. The commands and banner below are
kept as a runbook for future release lines, not as pending work.

```bash
# Requires `cargo login <token>` (token: https://crates.io/settings/tokens)
cargo yank batata-client --version 0.0.1
cargo yank batata-client --version 0.0.2
cargo yank batata-consul-client --version 0.0.1
cargo yank batata-consul-client --version 0.0.2

# Undo a mistaken yank if needed:
# cargo yank --undo batata-client --version 0.0.2
# cargo yank --undo batata-consul-client --version 0.0.2
```

The Archived banner committed at the top of each standalone repository's
README points to the monorepo:

```text
> **Archived.** This repository contains the 0.0.x prototype of batata-client.
> 0.0.1 / 0.0.2 are yanked on crates.io. Development continues in the Batata
> workspace: https://github.com/easynet-cn/batata/tree/main/crates/batata-client
```

Use the analogous text for `batata-consul-client`, pointing at
`https://github.com/easynet-cn/batata/tree/main/crates/batata-consul-client`.

Archive each repository from GitHub Settings -> "Archive this repository", or
with the GitHub CLI (`gh repo archive easynet-cn/batata-client --yes` and
`gh repo archive easynet-cn/batata-consul-client --yes`). This step was
performed by the repository owner on 2026-11-14; `gh` is not required when the
Settings UI is used. Cargo credentials live in `~/.cargo/credentials.toml`
and are never committed.

## Project Statistics

- **~50,000+ lines** of Rust code
- **25 internal crates** in workspace
- **4047 unit tests** (`cargo test --workspace --exclude batata-integration-tests`, 2026-11-14; 0 failed / 33 ignored)
- **3 benchmark suites** for performance testing; absolute RPS is not a gate —
  use `scripts/bench_ab.py` or the same-binary A/B guards in the code (see
  ADR-0002 in [Architecture](architecture.md))

## Ignored test inventory

`#[ignore]` means the test does not exist as far as the gate is concerned. There
are 161 ignored Rust tests; they are **not** bulk-enabled. Classification
(2026-11-14; the 2026-11-08 census had 162):

| Reason string | Count | Interpretation |
|---|---|---|
| `requires running server` | 108 | Environment-dependent; includes 26 cases reclassified on 2026-11-14 from a stale "unimplemented" label |
| `#[ignore]` (no reason) | 16 | Environment-dependent; 4 of these sit in the unused `test_both_databases!` macro |
| `performance tests require specialized setup` | 11 | Environment-dependent; run via the perf gate |
| `requires test database` | 10 | Environment-dependent |
| `requires running server with Consul plugin` | 10 | Environment-dependent |
| `requires running gRPC server` | 2 | Environment-dependent |
| `requires PostgreSQL database` | 2 | Environment-dependent |
| `requires MySQL database` | 2 | Environment-dependent |

All 161 are environment-dependent. On 2026-11-14 the 26 stale
`feature not implemented yet` labels were corrected to
`requires running server`: the endpoints exist, but all 26 tests log in
through a live server first, so they cannot be enabled in the unit gate. The
single `cluster gate removed; needs Raft status replication first` entry was
removed from the inventory entirely: Raft status replication landed in
`27e72b00`, the responsibility gate is back in `HealthCheckReactor`, and that
test now runs in the normal unit suite. Per-node check identity (for example
`serfHealth` registered by several Consul agents) is handled by
`InstanceCheckConfig::registry_key()` / `qualify_check_key()` since
`d53093ca`, so no functional gap remains in this inventory. None of the
ignored tests are enabled here; the authoritative source is the
`#[ignore = "..."]` reason string in each file.
