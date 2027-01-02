#!/usr/bin/env python3
"""Generate a self-contained podman-compose file for one Consul sdk-ab side.

Usage:
    gen_compose.py <baseline|batata> <acl-off|acl-on> <out.yml>

The generated stack has two services:
    consul       upstream Consul 2.1.1 (dev/standalone) or batata with the
                 Consul plugin enabled, both reachable at alias `consul-upstream`
    sdk-runner   the UNMODIFIED consul-go-tests suite, pointed at the server
                 through CONSUL_HTTP_ADDR / CONSUL_HTTP_TOKEN

Two bind mounts are required at runtime:
    CAPTURE_DIR  -> /captures   (reserved for the Phase-2 recording proxy)
    RESULT_DIR   -> /results    (go test -json output)

The two ACL profiles are configured equivalently on both sides:
    acl-off  ACL disabled (Consul dev default and batata's shipped default)
    acl-on   ACL enabled, initial management token `root`, deny default policy
             (matches batata's RulePolicy::Deny; upstream's `allow` default
             would otherwise make no-token cases diverge for config reasons)

No cross-node tests are advertised: cluster_test.go skips unless
CONSUL_CLUSTER_NODE1/2/3 are set, so both sides run the same standalone shape.
"""
from __future__ import annotations

import sys
from pathlib import Path

BASELINE_IMAGE = "docker.io/hashicorp/consul:2.1.1"
BATATA_IMAGE = "batata-compat:local"
GO_IMAGE = "batata-sdk-ab-consul-go:local"


def registry_baseline(acl: str) -> str:
    # Upstream Consul -dev starts with ACL disabled; CONSUL_LOCAL_CONFIG writes
    # an extra config file that the image entrypoint loads via -config-dir.
    # Limits.HTTPMaxConnsPerClient defaults to 200 in 2.x and the suite opens
    # more concurrent connections than that, producing HTTP 429s that batata
    # (no such limit) never emits. Raise it so the A/B measures behaviour, not
    # the upstream rate limiter. Container ulimit is 1048576, so 8192 is safe.
    limits = '"limits":{"http_max_conns_per_client":8192,"grpc_max_conns_per_client":8192},'
    local_config = (
        '{' + limits + '"acl":{"enabled":false,"default_policy":"allow"}}'
        if acl == "acl-off"
        else '{' + limits + '"acl":{"enabled":true,"default_policy":"deny","tokens":{"initial_management":"root"}}}'
    )
    return f"""
  consul:
    image: ${{BASELINE_IMAGE:-{BASELINE_IMAGE}}}
    environment:
      CONSUL_LOCAL_CONFIG: '{local_config}'
    command: agent -dev -client=0.0.0.0 -node=c1 -log-level=warn
    healthcheck:
      # /v1/status/leader is ACL-gated on batata but not on upstream; sending
      # the management token keeps the healthcheck equivalent under ACL-on.
      test: ["CMD", "curl", "-sf", "-H", "X-Consul-Token: root", "http://127.0.0.1:8500/v1/status/leader"]
      interval: 5s
      timeout: 3s
      retries: 40
      start_period: 10s
    ports:
      - "127.0.0.1:${{CONSUL_PORT:-19120}}:8500"
    networks:
      sdkabc:
        aliases: [consul-upstream]
"""


def registry_batata(acl: str) -> str:
    acl_flags = (
        ["--batata.plugin.consul.acl.enabled=false"]
        if acl == "acl-off"
        else [
            "--batata.plugin.consul.acl.enabled=true",
            "--batata.plugin.consul.acl.tokens.initial_management=root",
        ]
    )
    common = [
        "-m", "standalone",
        "-d", "merged",
        "--batata.sql.init.platform=embedded",
        "--batata.persistence.embedded.data_dir=/app/data/store",
        "--batata.plugin.consul.enabled=true",
        "--batata.plugin.consul.node_name=c1",
        "--batata.core.auth.enabled=false",
        "--batata.core.auth.admin.enabled=false",
        "--batata.core.auth.console.enabled=false",
        "--batata.tls.enabled=false",
    ] + acl_flags
    cmd = "\n".join(f"      - {a}" for a in common)
    return f"""
  consul:
    image: ${{BATATA_IMAGE:-{BATATA_IMAGE}}}
    environment:
      BATATA_SERVER_IP: 0.0.0.0
      BATATA_LOG_LEVEL: info
      RUST_LOG: info
    healthcheck:
      # /v1/status/leader is ACL-gated on batata but not on upstream; sending
      # the management token keeps the healthcheck equivalent under ACL-on.
      test: ["CMD", "curl", "-sf", "-H", "X-Consul-Token: root", "http://127.0.0.1:8500/v1/status/leader"]
      interval: 5s
      timeout: 3s
      retries: 60
      start_period: 15s
    ports:
      - "127.0.0.1:${{CONSUL_PORT:-19120}}:8500"
    command:
{cmd}
    volumes:
      - consul-data:/app/data
    networks:
      sdkabc:
        aliases: [consul-upstream]
"""


def compatible_proxy() -> str:
    """Phase-2 dumb recording proxy: captures every C2S/S2C HTTP exchange."""
    return """
  compat-proxy:
    image: ${PROXY_IMAGE:-batata-consul-diff-proxy:local}
    environment:
      UPSTREAM_CONSUL_HTTP: consul-upstream:8500
      CAPTURE_DIR: /captures
    ports:
      - "127.0.0.1:${CONSUL_PROXY_PORT:-19220}:8500"
    healthcheck:
      test: ["CMD", "/usr/local/bin/consul-proxy", "-healthcheck"]
      interval: 3s
      timeout: 2s
      retries: 30
      start_period: 5s
    depends_on:
      consul: { condition: service_healthy }
    volumes:
      - type: bind
        source: ${CAPTURE_DIR}
        target: /captures
    networks:
      - sdkabc
"""


def runner_go() -> str:
    return f"""
  sdk-runner:
    image: ${{GO_IMAGE:-{GO_IMAGE}}}
    environment:
      CONSUL_HTTP_ADDR: compat-proxy:8500
      CONSUL_HTTP_TOKEN: root
    depends_on:
      compat-proxy: {{ condition: service_healthy }}
    volumes:
      - type: bind
        source: ${{RESULT_DIR}}
        target: /results
      - type: bind
        source: ${{CAPTURE_DIR}}
        target: /captures
    networks:
      - sdkabc
"""


def build(combo: str, acl: str) -> str:
    if combo == "baseline":
        registry, volumes = registry_baseline(acl), ""
    elif combo == "batata":
        registry, volumes = registry_batata(acl), "\nvolumes:\n  consul-data:\n"
    else:
        raise ValueError(f"unknown combo: {combo}")
    if acl not in ("acl-off", "acl-on"):
        raise ValueError(f"unknown acl profile: {acl}")

    return f"""# Generated by compat/consul/sdk-ab/scripts/gen_compose.py for {combo}/{acl}
services:
{registry}
{compatible_proxy()}
{runner_go()}
networks:
  sdkabc:
    name: ${{COMPOSE_PROJECT_NAME:-sdkabc}}-net
{volumes}"""


def main(argv: list[str]) -> int:
    if len(argv) != 4:
        print(__doc__, file=sys.stderr)
        return 2
    combo, acl, out = argv[1], argv[2], argv[3]
    try:
        text = build(combo, acl)
    except ValueError as exc:
        print(str(exc), file=sys.stderr)
        return 1
    Path(out).write_text(text)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
