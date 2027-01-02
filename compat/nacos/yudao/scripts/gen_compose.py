#!/usr/bin/env python3
"""Generate a self-contained podman-compose file for one combo.

Usage:
    gen_compose.py <combo> <out.yml>

Combos:
    baseline            upstream Nacos 3.3.2 registry (embedded Derby)
    baseline-330        legacy alias for the same 3.3.2 baseline
    baseline-mysql      upstream Nacos 3.3.2, external MySQL (batata/nacos_<batch> A/B DB)
    baseline-postgres   upstream Nacos 3.3.2, external PostgreSQL
    standalone-rock     batata standalone, embedded RocksDB
    standalone-mysql    batata standalone, external MySQL
    standalone-postgres batata standalone, external PostgreSQL
    cluster-rock        3-node Raft, embedded RocksDB per node
    cluster-mysql       3-node Raft, shared external MySQL
    cluster-postgres    3-node Raft, shared external PostgreSQL

Every combo gets unique volume names derived from the run id, so each starts
with a clean store (stale Raft votes/logs are a known gate failure).
"""
from __future__ import annotations

import os
import re
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from gen_baseline_db_compose import upstream_db_env, upstream_db_service

COMBOS = {
    "baseline", "baseline-330", "baseline-mysql", "baseline-postgres",
    "standalone-rock", "standalone-mysql", "standalone-postgres",
    "cluster-rock", "cluster-mysql", "cluster-postgres",
}
NACOS_IMAGES = {
    "baseline": "docker.io/nacos/nacos-server:v3.3.2",
    # Historical combo name retained for report continuity; now same latest pin.
    "baseline-330": "docker.io/nacos/nacos-server:v3.3.2",
    "baseline-mysql": "docker.io/nacos/nacos-server:v3.3.2",
    "baseline-postgres": "docker.io/nacos/nacos-server:v3.3.2",
}
AUTH_OFF = [
    "--batata.core.auth.enabled=false",
    "--batata.core.auth.admin.enabled=false",
    "--batata.core.auth.console.enabled=false",
    "--batata.tls.enabled=false",
]


def san(s: str) -> str:
    return re.sub(r"[^a-z0-9_]", "_", s.lower())


def cmd_block(args: list[str]) -> str:
    return "    command:\n" + "\n".join(f"      - {a}" for a in args)


def registry_nacos(image: str, extra_env: str = "", depends_on: str = "") -> str:
    return f"""
  nacos:
    image: {image}
    environment:
      MODE: standalone
      NACOS_AUTH_ENABLE: "false"
{extra_env}      # Nacos 3 returns HTTP 410 for the deprecated v2 config admin API unless
      # this compatibility switch is on. Enable it so the baseline accepts the
      # exact same v2 seed requests as batata (fair A/B comparison).
      NACOS_CORE_API_COMPATIBILITY_ADMIN_ENABLED: "true"
      NACOS_AUTH_TOKEN: Y29tcGF0LWJhc2VsaW5lLW9ubHktc2VjcmV0LWtleS0yMDI2
      NACOS_AUTH_IDENTITY_KEY: serverIdentity
      NACOS_AUTH_IDENTITY_VALUE: compat-baseline
      JVM_XMS: 256m
      JVM_XMX: 384m
      JVM_XMN: 128m
    healthcheck:
      test: ["CMD", "bash", "-c", "</dev/tcp/127.0.0.1/8848 && </dev/tcp/127.0.0.1/9848"]
      interval: 10s
      timeout: 5s
      retries: 45
      start_period: 40s
{depends_on}    networks:
      compat:
        aliases: [nacos-upstream]
"""


def batata_service(name: str, port: int, aliases: str, deploy: str, store: str,
                   pfx: list[str], extra: list[str] | None = None) -> str:
    args = ["-m", "cluster" if deploy in ("merged", "server") and "c1" in name or port != 8848 and name.startswith("batata-c") else "standalone",
            "-d", deploy]
    # Explicit mode is clearer: caller passes full argv instead.
    return ""  # replaced by batata_service_explicit


def batata_node(name: str, port: int, aliases: str, mode: str, deploy: str,
                args: list[str], console_port: int | None = None) -> str:
    # Admin routes (/nacos/v3/admin/...) live on the MAIN HTTP server, not the
    # console server, so always probe the node's main port.
    health_port = port
    health_path = "/nacos/v3/admin/core/state/liveness"
    text = f"""
  {name}:
    image: batata-compat:local
    environment:
      BATATA_LOG_LEVEL: info
      RUST_LOG: info
    healthcheck:
      test: ["CMD", "curl", "-sf", "http://127.0.0.1:{health_port}{health_path}"]
      interval: 10s
      timeout: 5s
      retries: 60
      start_period: 60s
"""
    text += f"""    networks:
      compat:
        aliases: [{aliases}]
"""
    text += cmd_block(["-m", mode, "-d", deploy] + args) + "\n"
    text += f"    volumes:\n      - {name}-data:/app/data\n"
    return text


def proxy_service(registry: str) -> str:
    """Multi-listener recording proxy; all yudao/seed traffic passes through it."""
    return f"""
  compat-proxy:
    image: batata-compat-proxy:local
    environment:
      UPSTREAM_REGISTRY_HTTP: nacos-upstream:8848
      UPSTREAM_REGISTRY_GRPC: nacos-upstream:9848
      UPSTREAM_GATEWAY_HTTP: gateway:48080
      CAPTURE_DIR: /captures
    ports:
      - "127.0.0.1:${{REGISTRY_PORT:-18848}}:8848"
      - "127.0.0.1:${{GW_PORT:-48080}}:48080"
    healthcheck:
      test: ["CMD", "/usr/local/bin/compat-proxy", "-healthcheck"]
      interval: 3s
      timeout: 2s
      retries: 30
      start_period: 5s
    depends_on:
      {registry}: {{ condition: service_healthy }}
    volumes:
      - type: bind
        source: ${{RUN_DIR}}/captures
        target: /captures
    networks:
      compat:
        aliases: [nacos, compat-proxy]
"""


def db_service(name: str, platform: str, db_name: str = "batata") -> str:
    if platform == "mysql":
        image = "docker.io/library/mysql:8.4"
        env = (f"MYSQL_ROOT_PASSWORD: root\n      MYSQL_DATABASE: {db_name}\n"
               "      MYSQL_USER: batata\n      MYSQL_PASSWORD: batata")
        check = "mysqladmin ping -h 127.0.0.1 -u root -proot --silent"
        mount = "/var/lib/mysql"
        # The compat image is built without mysql-rsa; use the same auth plugin
        # as deploy/compose/podman-compose.test.yml for mysql:8.4.
        command = ("    command:\n"
                   "      - --character-set-server=utf8mb4\n"
                   "      - --collation-server=utf8mb4_unicode_ci\n"
                   "      - --mysql-native-password=ON\n")
        # --mysql-native-password=ON only enables the plugin; MYSQL_USER is
        # still created with caching_sha2_password, so override it at init.
        extra_volumes = ("      - type: bind\n"
                         "        source: ${RUN_DIR}/mysql-init.sql\n"
                         "        target: /docker-entrypoint-initdb.d/01-mysql-native.sql\n"
                         "        read_only: true\n")
    else:
        image = "docker.io/library/postgres:18"
        env = f"POSTGRES_DB: {db_name}\n      POSTGRES_USER: batata\n      POSTGRES_PASSWORD: batata"
        check = f"pg_isready -U batata -d {db_name}"
        mount = "/var/lib/postgresql"
        command = ""
        extra_volumes = ""
    return f"""
  {name}:
    image: {image}
{command}    environment:
      {env}
    healthcheck:
      test: ["CMD-SHELL", "{check}"]
      interval: 5s
      timeout: 3s
      retries: 45
      start_period: 30s
    volumes:
      - {name}-data:{mount}
{extra_volumes}    networks: [compat]
"""


def platform_args(platform: str, db_host: str, db_name: str = "batata") -> list[str]:
    if platform in ("embedded", "rock"):
        return ["--batata.sql.init.platform=embedded"]
    if platform == "mysql":
        return ["--batata.sql.init.platform=mysql",
                f"--db-url=mysql://batata:batata@{db_host}:3306/{db_name}"]
    if platform == "postgres":
        return ["--batata.sql.init.platform=postgresql",
                f"--db-url=postgres://batata:batata@{db_host}:5432/{db_name}"]
    raise ValueError(platform)


def registry_body(combo: str, batata_db: str = "batata",
                  nacos_db: str = "nacos") -> tuple[str, list[str], str | None]:
    """Returns (yaml fragment, volume names, optional init SQL filename)."""
    if combo in ("baseline-mysql", "baseline-postgres"):
        platform = combo.split("-", 1)[1]
        db_host = f"nacosdb-{platform}"
        db_yaml, init_sql = upstream_db_service(platform, db_host, nacos_db, "init-schema.sql")
        env = upstream_db_env(platform, db_host, nacos_db)
        env += (
            '      NACOS_CORE_AUTH_ENABLED: "false"\n'
            '      NACOS_CORE_AUTH_ADMIN_ENABLED: "false"\n'
            '      NACOS_CORE_AUTH_CONSOLE_ENABLED: "false"\n'
        )
        dep = f"    depends_on:\n      {db_host}: {{ condition: service_healthy }}\n"
        return (registry_nacos(NACOS_IMAGES[combo], env, dep) + db_yaml,
                [db_host + "-data"], init_sql)
    if combo in NACOS_IMAGES:
        extra_env = ""
        if combo == "baseline-330":
            # Nacos 3.3 enables SDK/admin/console auth by default; the old
            # NACOS_AUTH_ENABLE switch no longer disables admin auth.
            extra_env = (
                '      NACOS_CORE_AUTH_ENABLED: "false"\n'
                '      NACOS_CORE_AUTH_ADMIN_ENABLED: "false"\n'
                '      NACOS_CORE_AUTH_CONSOLE_ENABLED: "false"\n'
            )
        return registry_nacos(NACOS_IMAGES[combo], extra_env), [], None
    if combo.startswith("standalone-"):
        platform = combo.split("-", 1)[1]
        if platform == "rock":
            platform = "embedded"
        db_host = f"batadb-{platform}" if platform != "embedded" else ""
        args = platform_args(platform, db_host, batata_db) + AUTH_OFF + [
            "--batata.persistence.embedded.data_dir=/app/data/store",
        ]
        text = batata_node("batata", 8848, "nacos-upstream", "standalone", "merged", args)
        vols = ["batata-data"]
        if platform != "embedded":
            # depends_on must attach to the batata service, before the DB block.
            text += "    depends_on:\n      " + db_host + ": { condition: service_healthy }\n"
            text += db_service(db_host, platform, batata_db)
            vols.append(db_host + "-data")
        return text, vols, None

    platform = combo.split("-", 1)[1]
    if platform == "rock":
        platform = "embedded"
    db_host = f"batadb-{platform}" if platform != "embedded" else ""
    pfx = platform_args(platform, db_host, batata_db)
    members = "batata-c1:8848?node_id=1,batata-c2:8858?node_id=2,batata-c3:8868?node_id=3"
    text, vols = "", []
    for i, (name, port) in enumerate([("batata-c1", 8848), ("batata-c2", 8858), ("batata-c3", 8868)], 1):
        aliases = "nacos-upstream, batata-c1" if i == 1 else name
        deploy = "merged" if i == 1 else "server"
        args = [f"--batata.member.list={members}", f"--batata.server.main.port={port}"]
        args += pfx + AUTH_OFF + ["--batata.persistence.embedded.data_dir=/app/data/store"]
        if i == 1:
            args += ["--batata.console.port=8081"]
        text += batata_node(name, port, aliases, "cluster", deploy, args)
        if platform != "embedded":
            # Every node connects to the external DB; wait for its alias/DNS
            # and schema health before starting the Raft group.
            text += "    depends_on:\n      " + db_host + ": { condition: service_healthy }\n"
        vols.append(name + "-data")
    if platform != "embedded":
        text += db_service(db_host, platform, batata_db)
        vols.append(db_host + "-data")
    return text, vols, None


def yudao_services() -> str:
    return """
  ydb:
    image: docker.io/library/mysql:8.4
    environment:
      TZ: Asia/Shanghai
      MYSQL_DATABASE: ${YUDAO_DB:-yudao_compat}
      MYSQL_ROOT_PASSWORD: ${YUDAO_DB_ROOT_PASSWORD:-Root@Compat2026}
      MYSQL_USER: ${YUDAO_DB_USER:-yudao}
      MYSQL_PASSWORD: ${YUDAO_DB_PASSWORD:-Yudao@Compat2026}
    volumes:
      - ydb-data:/var/lib/mysql
      - type: bind
        source: ${YUDAO_SQL}
        target: /docker-entrypoint-initdb.d/01-ruoyi-vue-pro.sql
        read_only: true
        bind:
          create_host_path: false
    healthcheck:
      test: ["CMD-SHELL", "mysqladmin ping -h 127.0.0.1 -u root -p\\"$$MYSQL_ROOT_PASSWORD\\" --silent"]
      interval: 5s
      timeout: 5s
      retries: 40
      start_period: 45s
    networks: [compat]

  yredis:
    image: docker.io/library/redis:7.4-alpine
    command: ["redis-server", "--appendonly", "yes", "--requirepass", "${YUDAO_REDIS_PASSWORD:-Redis@Compat2026}"]
    environment:
      REDISCLI_AUTH: ${YUDAO_REDIS_PASSWORD:-Redis@Compat2026}
    volumes:
      - yredis-data:/data
    healthcheck:
      test: ["CMD", "redis-cli", "ping"]
      interval: 5s
      timeout: 3s
      retries: 20
    networks: [compat]

  gateway:
    image: yudao-gateway:compat
    environment:
      <<: *common-env
    # No host port: the recording proxy owns ${GW_PORT} and forwards here,
    # so probe HTTP traffic is captured on the yudao-http plane.
    expose:
      - "48080"
    depends_on:
      ydb: { condition: service_healthy }
      yredis: { condition: service_healthy }
    networks: [compat]

  system-server:
    image: yudao-system-server:compat
    environment:
      <<: *app-env
      YUDAO_CAPTCHA_ENABLE: "false"
    depends_on:
      ydb: { condition: service_healthy }
      yredis: { condition: service_healthy }
    networks: [compat]

  infra-server:
    image: yudao-infra-server:compat
    environment:
      <<: *app-env
    depends_on:
      ydb: { condition: service_healthy }
      yredis: { condition: service_healthy }
    networks: [compat]
"""


def volumes_block(vols: list[str], run: str, combo: str) -> str:
    # Scope every volume (including yudao's ydb-data/yredis-data) to both run
    # and combo. Previously ydb-data was run-scoped only, so keeping volumes
    # across combos leaked the first combo's yudao business DB grants to the
    # next combo (which uses a different YUDAO_DB name).
    all_vols = ["ydb-data", "yredis-data"] + vols
    lines = ["", "volumes:"]
    for v in all_vols:
        lines.append(f"  {v}:")
        lines.append(f"    name: ydc_{san(run)}_{san(combo)}_{san(v)}")
    return "\n".join(lines)


def build(combo: str, run: str, batata_db: str = "batata",
          nacos_db: str = "nacos") -> tuple[str, str | None]:
    project = f"ydc_{san(run)}_{san(combo)}"
    head = f"""# GENERATED by compat/nacos/yudao/scripts/gen_compose.py -- do not edit.
# combo: {combo}   run: {run}
name: {project}

x-common-env: &common-env
  SPRING_PROFILES_ACTIVE: dev
  JAVA_OPTS: ${{JAVA_OPTS:--Xms256m -Xmx384m}}
  SPRING_CLOUD_NACOS_SERVER_ADDR: nacos:8848
  SPRING_CLOUD_NACOS_DISCOVERY_NAMESPACE: ${{REGISTRY_NS:-public}}
  SPRING_CLOUD_NACOS_DISCOVERY_GROUP: ${{REGISTRY_GROUP:-DEFAULT_GROUP}}
  SPRING_CLOUD_NACOS_CONFIG_NAMESPACE: ${{REGISTRY_NS:-public}}
  SPRING_CLOUD_NACOS_CONFIG_GROUP: ${{REGISTRY_GROUP:-DEFAULT_GROUP}}

x-app-env: &app-env
  <<: *common-env
  SPRING_DATASOURCE_DYNAMIC_DATASOURCE_MASTER_URL: jdbc:mysql://ydb:3306/${{YUDAO_DB:-yudao_compat}}?useSSL=false&serverTimezone=Asia/Shanghai&allowPublicKeyRetrieval=true&nullCatalogMeansCurrent=true&rewriteBatchedStatements=true
  SPRING_DATASOURCE_DYNAMIC_DATASOURCE_MASTER_USERNAME: ${{YUDAO_DB_USER:-yudao}}
  SPRING_DATASOURCE_DYNAMIC_DATASOURCE_MASTER_PASSWORD: ${{YUDAO_DB_PASSWORD:-Yudao@Compat2026}}
  SPRING_DATASOURCE_DYNAMIC_DATASOURCE_SLAVE_URL: jdbc:mysql://ydb:3306/${{YUDAO_DB:-yudao_compat}}?useSSL=false&serverTimezone=Asia/Shanghai&allowPublicKeyRetrieval=true&nullCatalogMeansCurrent=true&rewriteBatchedStatements=true
  SPRING_DATASOURCE_DYNAMIC_DATASOURCE_SLAVE_USERNAME: ${{YUDAO_DB_USER:-yudao}}
  SPRING_DATASOURCE_DYNAMIC_DATASOURCE_SLAVE_PASSWORD: ${{YUDAO_DB_PASSWORD:-Yudao@Compat2026}}
  SPRING_DATA_REDIS_HOST: yredis
  SPRING_DATA_REDIS_PORT: 6379
  SPRING_DATA_REDIS_PASSWORD: ${{YUDAO_REDIS_PASSWORD:-Redis@Compat2026}}
  XXL_JOB_ENABLED: "false"
  YUDAO_DEMO: "false"

services:
"""
    reg, vols, init_sql = registry_body(combo, batata_db, nacos_db)
    registry_name = "nacos" if combo in NACOS_IMAGES else (
        "batata" if combo.startswith("standalone-") else "batata-c1"
    )
    text = (head + reg + proxy_service(registry_name) + yudao_services()
            + volumes_block(vols, run, combo) + """

networks:
  compat:
    name: ydcompat-net
""")
    return text, init_sql


def main(argv: list[str]) -> int:
    if len(argv) not in (3, 4):
        print(__doc__, file=sys.stderr)
        return 2
    combo, out = argv[1], argv[2]
    if combo not in COMBOS:
        print(f"unknown combo: {combo}", file=sys.stderr)
        return 2
    outp = Path(out)
    # Third arg is the run id; older callers passed only <combo> <out.yml>.
    run = argv[3] if len(argv) == 4 else outp.parent.name
    batata_db = os.environ.get("BATATA_DB_NAME", "batata")
    nacos_db = os.environ.get("NACOS_DB_NAME", "nacos")
    text, init_sql = build(combo, run, batata_db, nacos_db)
    if combo.endswith("-mysql") and not combo.startswith("baseline-"):
        (outp.parent / "mysql-init.sql").write_text(
            "ALTER USER 'batata'@'%' IDENTIFIED WITH mysql_native_password BY 'batata';\n"
        )
    if init_sql is not None:
        (outp.parent / "init-schema.sql").write_text(init_sql, encoding="utf-8")
    outp.write_text(text, encoding="utf-8")
    print(f"wrote {out}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
