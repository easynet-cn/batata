#!/usr/bin/env python3
"""Generate an isolated podman-compose file for one Apollo sdk-diff side.

Usage: gen_compose.py <baseline|batata> <out.yml>

Both sides put the recording proxy in front of the service under test so the
same suite drives the same wire shapes through one HTTP entry point:

  baseline: proxy -> configservice / adminservice / portal (upstream 3.1.0)
  batata:   proxy -> batata (single port, Apollo plugin enabled)

The proxy captures raw C2S/S2C records into CAPTURE_DIR. Interpretation is
offline in scripts/analyze.py. SQL seeds and portal env files are repo-local
because /tmp bind mounts are not visible inside the Podman VM here.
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

CONSUMER_SEED = r"""
USE `ApolloPortalDB`;
INSERT INTO `Users` (`Username`,`Password`,`UserDisplayName`,`Email`,`Enabled`)
VALUES ('test','$2a$10$7r20uS.BQ9uBpf3Baj3uQOZvMVvB1RN3PYoKE94gtz2.WAOuiiwXS','test','test@example.com',1),
       ('Test Owner','$2a$10$7r20uS.BQ9uBpf3Baj3uQOZvMVvB1RN3PYoKE94gtz2.WAOuiiwXS','Test Owner','test@example.com',1);
INSERT INTO `Authorities` (`Username`,`Authority`)
VALUES ('test','ROLE_user'), ('Test Owner','ROLE_user');
INSERT INTO `Consumer` (`Id`,`AppId`,`Name`,`OrgId`,`OrgName`,`OwnerName`,`OwnerEmail`,
  `DataChange_CreatedBy`,`DataChange_LastModifiedBy`)
VALUES (1,'compat-consumer','Compat Consumer','TEST','Test Org','test','test@example.com','apollo','apollo');
INSERT INTO `ConsumerToken` (`Id`,`ConsumerId`,`Token`,`RateLimit`,`Expires`,
  `DataChange_CreatedBy`,`DataChange_LastModifiedBy`)
VALUES (1,1,'admin',0,'2099-01-01 00:00:00','apollo','apollo');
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
    upstream = Path("/Users/terry/work/github/easynet-cn/apollo/scripts/sql/profiles/mysql-default")
    sql_dir.mkdir(parents=True, exist_ok=True)
    for name, src in (
        ("01-apolloconfigdb.sql", "apolloconfigdb.sql"),
        ("02-apolloportaldb.sql", "apolloportaldb.sql"),
    ):
        (sql_dir / name).write_bytes((upstream / src).read_bytes())
    (sql_dir / "03-compat-consumer.sql").write_text(CONSUMER_SEED)
    cfg_dir.mkdir(parents=True, exist_ok=True)
    env = cfg_dir / "apollo-env.properties"
    env.write_text("".join(f"{name}.meta=http://config:8080\n" for name in
                           ("local", "dev", "fat", "uat", "lpt", "pro")))
    return str(env)


def proxy(config_url: str, portal_url: str, admin_url: str, deps: str) -> str:
    return f"""
  proxy:
    image: ${{PROXY_IMAGE:-{PROXY_IMAGE}}}
    environment:
      APOLLO_CONFIG_URL: {config_url}
      APOLLO_PORTAL_URL: {portal_url}
      APOLLO_ADMIN_URL: {admin_url}
      CAPTURE_DIR: /captures
    depends_on:
{deps}
    healthcheck:
      # /configs without path params hangs upstream; /services/config is the
      # fast meta endpoint both sides serve.
      test: ["CMD-SHELL", "curl -s -o /dev/null http://127.0.0.1:8080/services/config"]
      interval: 5s
      timeout: 5s
      retries: 40
      start_period: 5s
    ports:
      - "127.0.0.1:${{APOLLO_PORT:-19230}}:8080"
    volumes:
      - type: bind
        source: ${{CAPTURE_DIR}}
        target: /captures
    networks: [apolloab]
"""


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
    # Direct host port for the persisted-state probe (bypasses the proxy).
    ports:
      - "127.0.0.1:${{APOLLO_CONFIG_DIRECT_PORT:-19240}}:8080"
    healthcheck:
      test: ["CMD-SHELL", "curl -sf http://127.0.0.1:8080/health"]
      interval: 5s
      timeout: 5s
      retries: 60
      start_period: 30s
    networks: [apolloab]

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
    # Direct host port for the persisted-state probe (bypasses the proxy).
    ports:
      - "127.0.0.1:${{APOLLO_ADMIN_DIRECT_PORT:-19241}}:8090"
    healthcheck:
      test: ["CMD-SHELL", "curl -sf http://127.0.0.1:8090/health"]
      interval: 5s
      timeout: 5s
      retries: 60
      start_period: 30s
    networks: [apolloab]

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
    networks: [apolloab]
""" + proxy("config:8080", "portal:8070", "admin:8090",
               "      config: { condition: service_healthy }\n      portal: { condition: service_healthy }")


def batata() -> str:
    return f"""
  batata:
    image: ${{BATATA_IMAGE:-{BATATA_IMAGE}}}
    environment:
      BATATA_SERVER_IP: 0.0.0.0
      BATATA_LOG_LEVEL: info
      RUST_LOG: info
      # Discovery must advertise the proxy so /configs traffic is captured too.
      APOLLO_SERVICE_REGISTRY_URI: http://proxy:8080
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
    # Direct host ports for the persisted-state probe (bypasses the proxy).
    # Batata serves config/admin/portal on one port, so both map to 8080.
    ports:
      - "127.0.0.1:${{APOLLO_CONFIG_DIRECT_PORT:-19240}}:8080"
      - "127.0.0.1:${{APOLLO_ADMIN_DIRECT_PORT:-19241}}:8080"
    healthcheck:
      test: ["CMD-SHELL", "curl -sf http://127.0.0.1:8080/services/config"]
      interval: 5s
      timeout: 3s
      retries: 60
      start_period: 15s
    volumes:
      - batata-data:/app/data
    networks: [apolloab]
""" + proxy("batata:8080", "batata:8080", "batata:8080",
               "      batata: { condition: service_healthy }")


def build(combo: str, sql_dir: str) -> str:
    if combo == "baseline":
        registry, volumes = baseline(sql_dir), "\nvolumes:\n  mysql-data:\n"
    elif combo == "batata":
        registry, volumes = batata(), "\nvolumes:\n  batata-data:\n"
    else:
        raise ValueError(f"unknown combo: {combo}")
    return f"""# Generated by compat/apollo/sdk-diff/scripts/gen_compose.py for {combo}
services:
{registry}
  sdk-runner:
    image: ${{JAVA_IMAGE:-{JAVA_IMAGE}}}
    environment:
      APOLLO_META: http://proxy:8080
      APOLLO_OPENAPI_URL: http://proxy:8080
      APOLLO_OPENAPI_TOKEN: admin
    depends_on:
      proxy: {{ condition: service_healthy }}
    volumes:
      - type: bind
        source: ${{RESULT_DIR}}
        target: /results
    networks: [apolloab]
networks:
  apolloab:
{volumes}"""


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    combo, out = argv[1], Path(argv[2]).resolve()
    sql_dir, cfg_dir = out.parent / "sql", out.parent / "config"
    portal_env = sql_seed(sql_dir, cfg_dir)
    text = build(combo, str(sql_dir))
    if combo == "baseline":
        # The f-string above already rendered ${{...}} as ${...}.
        text = text.replace("${PORTAL_ENV_CONFIG}", portal_env)
    out.write_text(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
