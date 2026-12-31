# Nacos Configuration Mapping

This document maps Nacos configuration keys to their Batata equivalents. It exists
so that upstream Nacos configuration changes can be reviewed **without** copying
Nacos files into `conf/`.

- Upstream Nacos source: `distribution/conf/` (see the local checkout, e.g. `~/work/github/easynet-cn/nacos`)
- Upstream Nacos binary distribution: `~/work/nacos/conf/`
- Nacos reference files kept for comparison: [`conf/`](conf/) in this directory
- Upstream pin: [`UPSTREAM_PIN.txt`](conf/UPSTREAM_PIN.txt) = `0663cd1ea4a89409c8facfc2f28f4b9cbedcb00f` (Nacos 3.3.2 release revision; the compatibility baseline is 3.3.2 GA)
- Verify the pinned bytes: `python3 scripts/nacos_conf_drift.py --check-refs` (wired into `regression.sh --only check`)
- Detect upstream movement before a re-sync: `NACOS_SRC=~/work/github/easynet-cn/nacos python3 scripts/nacos_conf_drift.py --check-upstream`
- Re-sync the nine reference files from a specific upstream revision (also rewrites `UPSTREAM_PIN.txt` deterministically): `NACOS_SRC=~/work/github/easynet-cn/nacos python3 scripts/nacos_conf_drift.py --sync --commit 0663cd1ea`
- To diff Batata's runtime config against a local Nacos distribution: `scripts/diff-nacos-conf.sh`. It defaults to `~/work/nacos`; set `NACOS_CONF` to a source checkout's `distribution/conf` to compare against source HEAD. The binary distribution can lag the source, so prefer the pin checks above for the reference files.

## Naming convention

| | Nacos | Batata |
|---|---|---|
| Prefix | `nacos.` (plus Spring keys, e.g. `server.*`, `spring.*`, `db.*`) | flat `batata.*` |
| File | `application.properties` | `conf/application.yml` |
| Override | JVM `-D` / env | `BATATA_*` env or `--batata.<key>=<value>` CLI |

## Key mapping

### Server

| Nacos | Batata | Notes |
|---|---|---|
| `nacos.server.main.port` | `batata.server.main.port` | both default `8848` |
| `nacos.server.contextPath` | `batata.server.context_path` | both default `/nacos` |
| `nacos.console.port` | `batata.console.port` | ⚠️ Nacos `8080`, Batata **`8081`** (Batata reserves 8080 for the Apollo plugin) |
| `nacos.console.contextPath` | `batata.console.context_path` | both empty by default |
| `nacos.console.ui.enabled` | `batata.console.ui.enabled` | Batata serves [`batata-ui`](https://github.com/easynet-cn/batata-ui) from `console-ui/` |
| _(none)_ | `batata.deployment.type` | Batata-only: `merged` / `server` / `console` / `serverWithMcp` |
| `nacos.core.api.compatibility.enabled` (default `false`; replaces removed `*.admin.enabled` / `*.console.enabled`) | _(no switch)_ | Upstream gates deprecated v3 APIs; Batata keeps v1/v2/v3-compatible parameter handling in code, with no equivalent toggle |

### Datasource

| Nacos | Batata | Notes |
|---|---|---|
| `spring.sql.init.platform` / `nacos.plugin.datasource-dialect.type` | `batata.sql.init.platform` | `mysql` / `postgresql` / empty (= embedded RocksDB); H2 is opt-in upstream and unsupported by Batata |
| `nacos.plugin.datasource.db.url.0` (legacy `db.url.0`) | `batata.db.url` | Current upstream preferred key; legacy `db.*` remains an alias. Batata uses a plain URL, not JDBC |
| `nacos.plugin.datasource.db.user` / `.password` (legacy `db.user` / `db.password`) | _(encoded in `batata.db.url`)_ | |
| `nacos.plugin.datasource.db.num` (legacy `db.num`) | _(N/A)_ | Batata uses a single datasource |
| _(none)_ | `batata.db.migration.enabled` | Batata-only: SeaORM auto-migration (recommended) |

### Cluster

| Nacos | Batata | Notes |
|---|---|---|
| `nacos.member.list` | `batata.member.list` | comma-separated `ip:port?node_id=N` (explicit Raft id required in cluster mode); Batata also falls back to `conf/cluster.conf` |
| `nacos.core.member.lookup.type` | `batata.core.member.lookup.type` | `file` / `address-server` |
| `nacos.core.protocol.raft.data.*` | `batata.raft.*` | Batata uses OpenRaft, see `conf/application.yml` |
| `nacos.core.protocol.distro.data.*` | _(internal)_ | Distro (AP) timings are not exposed as config keys |

### Auth

| Nacos | Batata | Notes |
|---|---|---|
| `nacos.core.auth.enabled` | `batata.core.auth.enabled` | Nacos default changed `false` → `true` in 3.3; Batata's shipped `conf/application.yml` is also `true` (typed struct without config is `false`) |
| `nacos.core.auth.admin.enabled` | `batata.core.auth.admin.enabled` | |
| `nacos.core.auth.console.enabled` | `batata.core.auth.console.enabled` | |
| `nacos.plugin.auth.type` (legacy `nacos.core.auth.system.type`) | `batata.core.auth.system.type` | `nacos` / `ldap` / `oauth` (Nacos calls OIDC `oidc`); legacy alias still accepted upstream |
| `nacos.core.auth.server.identity.key` | `batata.core.auth.server.identity.key` | |
| `nacos.core.auth.server.identity.value` | `batata.core.auth.server.identity.value` | |
| `nacos.plugin.auth.nacos.token.secret.key` (legacy `nacos.core.auth.plugin.nacos.token.secret.key`) | `batata.core.auth.plugin.nacos.token.secret.key` | |
| `nacos.plugin.auth.nacos.token.expire.seconds` (legacy `nacos.core.auth.plugin.nacos.token.expire.seconds`) | `batata.core.auth.plugin.nacos.token.expire.seconds` | both default `18000` |
| `nacos.plugin.auth.nacos.caching.enabled` (legacy `nacos.core.auth.caching.enabled`) | `batata.core.auth.cache.*` | Batata splits cache TTL/capacity per area |

### gRPC

| Nacos | Batata | Notes |
|---|---|---|
| `nacos.remote.server.grpc.sdk.max-inbound-message-size` | `batata.remote.server.grpc.sdk.max_inbound_message_size` | Nacos uses `-`, Batata uses `_` |
| `nacos.remote.server.grpc.sdk.keep-alive-time` | `batata.remote.server.grpc.sdk.keep_alive_time` | |
| `nacos.remote.server.grpc.sdk.keep-alive-timeout` | `batata.remote.server.grpc.sdk.keep_alive_timeout` | |
| `nacos.remote.server.grpc.sdk.permit-keep-alive-time` | `batata.remote.server.grpc.sdk.permit_keep_alive_time` | |
| `nacos.remote.server.grpc.cluster.*` | `batata.remote.server.grpc.cluster.*` | |

### AI

| Nacos | Batata | Notes |
|---|---|---|
| `nacos.ai.mcp.registry.enabled` | `batata.ai.mcp.registry.enabled` | |
| `nacos.ai.registry.port` (Nacos 3.x) / `nacos.ai.mcp.registry.port` | `batata.ai.mcp.registry.port` | both default `9080` |

The pinned 3.3.x reference also adds `nacos.ai.resource.search.*`, `nacos.ai.ard.*`,
`nacos.ai.rad.capacity.*`, `nacos.plugin.ai-resource-import.*` and
`nacos.console.ai.mcp.import.*`. In 3.3.2 upstream further adds
`nacos.ai.resource.search.vector.qdrant.*` (Qdrant vector backend),
`nacos.config.history.clear.interval` (history cleanup schedule) and
`nacos.plugin.auth.nacos.token.fingerprint.required` (post-revocation token guard),
and renames the Spring Boot 4 properties `server.servlet.encoding.*` →
`spring.servlet.encoding.*` and `server.error.include-message` →
`spring.web.error.include-message`. Batata's AI resource search runs whenever its tables
exist and has no config knobs, so the upstream search/ARD/RAD keys have no Batata
equivalent (see [`ai/README.md`](ai/README.md)). Batata serves
`/v3/console/ai/mcp/importToolsFromMcp` but has no upstream-style private-address
allow-list switch yet; treat that as an unported upstream guard, not a Batata key.

### Istio MCP

| Nacos | Batata | Notes |
|---|---|---|
| `nacos.istio.mcp.server.enabled` | `batata.istio.mcp.server.enabled` | both default `false`; enables MCP `ResourceSource` plus the config-source ADS service on the same port |
| `nacos.istio.mcp.server.port` | `batata.istio.mcp.server.port` | both default `18848` |
| no upstream equivalent | `batata.istio.mcp.server.service-entry-port` | opt-in `0..=65535`, default `0` keeps upstream ServiceEntry port `0`; use a non-zero value for sinks such as Istio 1.15 that validate configs on ingest |
| `nacos.istio.domain.suffix` | `batata.istio.domain.suffix` | both default `nacos`; appended verbatim to generated MCP ServiceEntry hosts, so use `.example.test` for a DNS-style suffix |

### Not ported

| Nacos | Status |
|---|---|
| `nacos.security.ignore.urls` | Batata derives public paths in code |
| `nacos.naming.empty-service.*` | Batata handles empty-service cleanup internally |
| `nacos.k8s.sync.*` | Batata K8s sync is part of `batata-plugin-cloud` |
| `nacos.extension.naming.istio.enabled` | **Not ported by decision** — upstream Java package-scan/module gate; batata compiles Istio MCP into the server and uses `batata.istio.mcp.server.enabled` as the only actionable gate. `nacos.istio.enabled` does not exist upstream (verified at `b64bc9118` and `db1946649`). |
| Oracle / Derby / H2 datasources | **Not supported** — Batata supports only SeaORM-backed databases (MySQL, PostgreSQL) plus embedded RocksDB; upstream 3.3.2's opt-in H2 standalone engine is out of scope |

## Reference files in `conf/`

Files under [`conf/`](conf/) are upstream Nacos files kept only for comparison.
They are **not** read by Batata at runtime.

| File | Nacos origin |
|---|---|
| `UPSTREAM_PIN.txt` | batata-maintained pin + digests for all nine upstream-sourced files (not an upstream file) |
| `application.properties` | `distribution/conf/application.properties` |
| `cluster.conf.example` | `distribution/conf/cluster.conf.example` |
| `mysql-schema.sql` | `plugin-default-impl/nacos-default-datasource-plugin/nacos-datasource-plugin-mysql/src/main/resources/META-INF/mysql-schema.sql` |
| `pg-schema.sql` | `plugin-default-impl/nacos-default-datasource-plugin/nacos-datasource-plugin-postgresql/src/main/resources/META-INF/pg-schema.sql` |
| `pg-grant-nacos-readwrite.sql` | Nacos binary `conf/pg-grant-nacos-readwrite.sql` |
| `pg-upgrade-null-tenant-id.sql` | Nacos binary `conf/pg-upgrade-null-tenant-id.sql` |
| `1.4.0-ipv6_support-update.sql` | `distribution/conf/1.4.0-ipv6_support-update.sql` |
| `mysql-upgrade-visibility-permission-resource.sql` | Nacos (visibility/permission upgrade script) |
| `pg-upgrade-visibility-permission-resource.sql` | Nacos (visibility/permission upgrade script) |

Batata creates and migrates its own schema via SeaORM (`batata.db.migration.enabled`),
so these DDL files are reference material only.

### Files shared with Nacos that Batata *does* load

These live in the runtime `conf/` directory and are read by Batata
(`crates/batata-console/src/v3/server_state.rs`), but their upstream origin is Nacos
`distribution/conf/`:

- `announcement_en-US.conf`
- `announcement_zh-CN.conf`
- `console-guide.conf`
