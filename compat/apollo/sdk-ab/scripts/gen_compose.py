#!/usr/bin/env python3
"""Generate a self-contained podman-compose file for one Apollo sdk-ab side.

Usage:
    gen_compose.py <baseline|batata> <out.yml>

Baseline stack (upstream Apollo 3.1.0):
    mysql       MySQL 8.4 with upstream SQL seeds + one bootstrap consumer
    config      apollo-configservice:3.1.0  (SDK meta /configs /notifications)
    admin       apollo-adminservice:3.1.0   (admin REST behind portal)
    portal      apollo-portal:3.1.0         (/openapi/v1 + legacy WebAPI)
    proxy       single HTTP entry point: /openapi/* -> portal, else -> config
    sdk-runner  UNMODIFIED apollo-java-tests, pointed at the proxy

Batata stack:
    batata      batata-compat:local with the Apollo plugin (single port 8080)
    sdk-runner  same suite, pointed directly at batata

The proxy exists only on the baseline side because the suite assumes one URL
serves both SDK meta and OpenAPI; upstream splits those across two services.
It is a pure path router and records nothing in the behaviour harness.
"""
from __future__ import annotations

import sys
from pathlib import Path

MYSQL_IMAGE = "docker.io/library/mysql:8.4"
CONFIG_IMAGE = "docker.io/apolloconfig/apollo-configservice:3.1.0"
ADMIN_IMAGE = "docker.io/apolloconfig/apollo-adminservice:3.1.0"
PORTAL_IMAGE = "docker.io/apolloconfig/apollo-portal:3.1.0"
PROXY_IMAGE = "batata-apollo-ab-proxy:local"
BATATA_IMAGE = "batata-compat:local"
JAVA_IMAGE = "batata-sdk-ab-apollo-java:local"

# Suite sends Authorization: admin. Upstream's ConsumerAuthenticationFilter
# treats the header as an opaque consumer token, so seeding this literal token
# is the minimal config-equivalent identity. CREATE_APPLICATION on SystemRole
# lets each test create its app; assignAppRoleToSelf=true in the suite then
# binds the consumer to the app-master role for item/release operations.
CONSUMER_SEED = r"""
USE `ApolloPortalDB`;
-- The suite uses "test" as operator/owner; upstream resolves those through
-- the Users table, while the shipped seed only has "apollo".
INSERT INTO `Users` (`Username`,`Password`,`UserDisplayName`,`Email`,`Enabled`)
VALUES ('test','$2a$10$7r20uS.BQ9uBpf3Baj3uQOZvMVvB1RN3PYoKE94gtz2.WAOuiiwXS','test','test@example.com',1),
       ('Test Owner','$2a$10$7r20uS.BQ9uBpf3Baj3uQOZvMVvB1RN3PYoKE94gtz2.WAOuiiwXS','Test Owner','test@example.com',1);
INSERT INTO `Authorities` (`Username`,`Authority`)
VALUES ('test','ROLE_user'), ('Test Owner','ROLE_user');

-- Seed a consumer whose literal token matches the suite's placeholder.
INSERT INTO `Consumer` (`Id`,`AppId`,`Name`,`OrgId`,`OrgName`,`OwnerName`,`OwnerEmail`,
  `DataChange_CreatedBy`,`DataChange_LastModifiedBy`)
VALUES (1,'compat-consumer','Compat Consumer','TEST','Test Org','test','test@example.com','apollo','apollo');
INSERT INTO `ConsumerToken` (`Id`,`ConsumerId`,`Token`,`RateLimit`,`Expires`,
  `DataChange_CreatedBy`,`DataChange_LastModifiedBy`)
VALUES (1,1,'admin',0,'2099-01-01 00:00:00','apollo','apollo');
-- Role/Permission id 1001 is created here rather than at Portal startup so the
-- seed is deterministic; the startup initializer skips existing roles.
INSERT INTO `Permission` (`Id`,`PermissionType`,`TargetId`,`DataChange_CreatedBy`,`DataChange_LastModifiedBy`)
VALUES (1001,'CreateApplication','SystemRole','apollo','apollo');
INSERT INTO `Role` (`Id`,`RoleName`,`DataChange_CreatedBy`,`DataChange_LastModifiedBy`)
VALUES (1001,'CreateApplication+SystemRole','apollo','apollo');
INSERT INTO `RolePermission` (`Id`,`RoleId`,`PermissionId`,`DataChange_CreatedBy`,`DataChange_LastModifiedBy`)
VALUES (1001,1001,1001,'apollo','apollo');
INSERT INTO `ConsumerRole` (`Id`,`ConsumerId`,`RoleId`,`DataChange_CreatedBy`,`DataChange_LastModifiedBy`)
VALUES (1001,1,1001,'apollo','apollo');
"""


def sql_seed(sql_dir: Path, cfg_dir: Path) -> str:
    """Write ordered SQL init files and the portal env override the image reads."""
    upstream = Path("/Users/terry/work/github/easynet-cn/apollo/scripts/sql/profiles/mysql-default")
    sql_dir.mkdir(parents=True, exist_ok=True)
    for name, src in (
        ("01-apolloconfigdb.sql", "apolloconfigdb.sql"),
        ("02-apolloportaldb.sql", "apolloportaldb.sql"),
    ):
        (sql_dir / name).write_bytes((upstream / src).read_bytes())
    (sql_dir / "03-compat-consumer.sql").write_text(CONSUMER_SEED)

    # The official portal image uses this file (not DEV_META) to discover
    # services; point every env at the in-network configservice.
    cfg_dir.mkdir(parents=True, exist_ok=True)
    (cfg_dir / "apollo-env.properties").write_text(
        "local.meta=http://config:8080\n"
        "dev.meta=http://config:8080\n"
        "fat.meta=http://config:8080\n"
        "uat.meta=http://config:8080\n"
        "lpt.meta=http://config:8080\n"
        "pro.meta=http://config:8080\n"
    )
    return str(cfg_dir / "apollo-env.properties")


def baseline(sql_dir: str) -> str:
    return f"""
  mysql:
    image: ${{MYSQL_IMAGE:-{MYSQL_IMAGE}}}
    environment:
      MYSQL_ROOT_PASSWORD: apollo
      TZ: Asia/Shanghai
    command:
      - --character-set-server=utf8mb4
      - --collation-server=utf8mb4_unicode_ci
    volumes:
      - {sql_dir}:/docker-entrypoint-initdb.d:ro
      - mysql-data:/var/lib/mysql
    healthcheck:
      test: ["CMD-SHELL", "mysql -h 127.0.0.1 -uroot -p$$MYSQL_ROOT_PASSWORD -e 'SELECT 1'"]
      interval: 5s
      timeout: 5s
      retries: 40
      start_period: 20s
    networks: [apolloab]

  config:
    image: ${{CONFIG_IMAGE:-{CONFIG_IMAGE}}}
    environment:
      SPRING_PROFILES_ACTIVE: github,database-discovery
      SPRING_DATASOURCE_URL: jdbc:mysql://mysql:3306/ApolloConfigDB?characterEncoding=utf8&serverTimezone=Asia/Shanghai
      SPRING_DATASOURCE_USERNAME: root
      SPRING_DATASOURCE_PASSWORD: apollo
      SERVER_PORT: "8080"
      hostname: config
    depends_on:
      mysql: {{ condition: service_healthy }}
    healthcheck:
      test: ["CMD-SHELL", "curl -sf http://127.0.0.1:8080/health"]
      interval: 5s
      timeout: 5s
      retries: 60
      start_period: 30s
    networks:
      apolloab:
        aliases: [configservice]

  admin:
    image: ${{ADMIN_IMAGE:-{ADMIN_IMAGE}}}
    environment:
      SPRING_PROFILES_ACTIVE: github,database-discovery
      SPRING_DATASOURCE_URL: jdbc:mysql://mysql:3306/ApolloConfigDB?characterEncoding=utf8&serverTimezone=Asia/Shanghai
      SPRING_DATASOURCE_USERNAME: root
      SPRING_DATASOURCE_PASSWORD: apollo
      SERVER_PORT: "8090"
      hostname: admin
    depends_on:
      mysql: {{ condition: service_healthy }}
    healthcheck:
      test: ["CMD-SHELL", "curl -sf http://127.0.0.1:8090/health"]
      interval: 5s
      timeout: 5s
      retries: 60
      start_period: 30s
    ports:
      - "127.0.0.1:${{APOLLO_ADMIN_DIRECT_PORT:-19320}}:8090"
    networks:
      apolloab:
        aliases: [adminservice]

  portal:
    image: ${{PORTAL_IMAGE:-{PORTAL_IMAGE}}}
    environment:
      SPRING_PROFILES_ACTIVE: github,auth
      SPRING_DATASOURCE_URL: jdbc:mysql://mysql:3306/ApolloPortalDB?characterEncoding=utf8&serverTimezone=Asia/Shanghai
      SPRING_DATASOURCE_USERNAME: root
      SPRING_DATASOURCE_PASSWORD: apollo
      SERVER_PORT: "8070"
      APOLLO_PORTAL_ENVS: dev
      DEV_META: http://config:8080
    volumes:
      - ${{PORTAL_ENV_CONFIG}}:/apollo-portal/config/apollo-env.properties:ro
    depends_on:
      mysql: {{ condition: service_healthy }}
      admin: {{ condition: service_healthy }}
    healthcheck:
      test: ["CMD-SHELL", "curl -sf http://127.0.0.1:8070/health"]
      interval: 5s
      timeout: 5s
      retries: 60
      start_period: 30s
    networks:
      apolloab:
        aliases: [portal]

  proxy:
    image: ${{PROXY_IMAGE:-{PROXY_IMAGE}}}
    environment:
      APOLLO_CONFIG_URL: config:8080
      APOLLO_PORTAL_URL: portal:8070
      APOLLO_ADMIN_URL: admin:8090
      CAPTURE_DIR: /captures
    depends_on:
      config: {{ condition: service_healthy }}
      portal: {{ condition: service_healthy }}
    healthcheck:
      # No dedicated /health route; any HTTP response proves the router is up.
      test: ["CMD-SHELL", "curl -s -o /dev/null http://127.0.0.1:8080/configs"]
      interval: 5s
      timeout: 5s
      retries: 40
      start_period: 5s
    ports:
      - "127.0.0.1:${{APOLLO_PORT:-19220}}:8080"
    volumes:
      - type: bind
        source: ${{CAPTURE_DIR}}
        target: /captures
    networks:
      apolloab:
        aliases: [apollo-upstream]
"""


def batata() -> str:
    return f"""
  batata:
    image: ${{BATATA_IMAGE:-{BATATA_IMAGE}}}
    environment:
      BATATA_SERVER_IP: 0.0.0.0
      BATATA_LOG_LEVEL: info
      RUST_LOG: info
      # Batata's default registry URI is 127.0.0.1, which is unreachable from
      # the SDK runner container. Advertise the compose service name so the
      # Java client follows /services/config to the same reachable gateway.
      APOLLO_SERVICE_REGISTRY_URI: http://batata:8080
    command:
      - -m
      - standalone
      - -d
      - merged
      - --batata.sql.init.platform=embedded
      - --batata.persistence.embedded.data_dir=/app/data/store
      - --batata.plugin.apollo.enabled=true
      - --batata.plugin.apollo.port=8080
      - --batata.core.auth.enabled=false
      - --batata.core.auth.admin.enabled=false
      - --batata.core.auth.console.enabled=false
      - --batata.tls.enabled=false
    healthcheck:
      test: ["CMD-SHELL", "curl -sf http://127.0.0.1:8080/services/config"]
      interval: 5s
      timeout: 3s
      retries: 60
      start_period: 15s
    ports:
      - "127.0.0.1:${{APOLLO_CONFIG_DIRECT_PORT:-19420}}:8080"
      - "127.0.0.1:${{APOLLO_ADMIN_DIRECT_PORT:-19320}}:8080"
    volumes:
      - batata-data:/app/data
    networks:
      apolloab:
        aliases: [apollo-upstream]
"""


def batata_proxy() -> str:
    """Phase-2 recording proxy for batata (all three upstream URLs on one port)."""
    return f"""
  proxy:
    image: ${{PROXY_IMAGE:-{PROXY_IMAGE}}}
    environment:
      APOLLO_CONFIG_URL: batata:8080
      APOLLO_PORTAL_URL: batata:8080
      APOLLO_ADMIN_URL: batata:8080
      CAPTURE_DIR: /captures
    depends_on:
      batata: {{ condition: service_healthy }}
    healthcheck:
      test: ["CMD-SHELL", "curl -s -o /dev/null http://127.0.0.1:8080/configs"]
      interval: 5s
      timeout: 5s
      retries: 40
      start_period: 5s
    ports:
      - "127.0.0.1:${{APOLLO_PORT:-19220}}:8080"
    volumes:
      - type: bind
        source: ${{CAPTURE_DIR}}
        target: /captures
    networks:
      apolloab:
        aliases: [apollo-upstream]
"""


def runner(combo: str) -> str:
    gateway = "proxy"
    return f"""
  sdk-runner:
    image: ${{JAVA_IMAGE:-{JAVA_IMAGE}}}
    environment:
      APOLLO_META: http://{gateway}:8080
      APOLLO_OPENAPI_URL: http://{gateway}:8080
      APOLLO_OPENAPI_TOKEN: admin
    depends_on:
      {gateway}: {{ condition: service_healthy }}
    volumes:
      - type: bind
        source: ${{RESULT_DIR}}
        target: /results
    networks: [apolloab]
"""


def build(combo: str, sql_dir: str) -> str:
    if combo == "baseline":
        registry, volumes = baseline(sql_dir), "\nvolumes:\n  mysql-data:\n"
    elif combo == "batata":
        registry, volumes = batata(), "\nvolumes:\n  batata-data:\n"
    else:
        raise ValueError(f"unknown combo: {combo}")
    return f"""# Generated by compat/apollo/sdk-ab/scripts/gen_compose.py for {combo}
services:
{registry}
{batata_proxy() if combo == "batata" else ""}
{runner(combo)}
networks:
  apolloab:
{volumes}"""


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    combo, out = argv[1], Path(argv[2]).resolve()
    sql_dir = out.parent / "sql"
    cfg_dir = out.parent / "config"
    portal_env = sql_seed(sql_dir, cfg_dir)
    text = build(combo, str(sql_dir))
    if combo == "baseline":
        text = text.replace("${{PORTAL_ENV_CONFIG}}", portal_env)
    out.write_text(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
