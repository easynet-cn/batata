#!/usr/bin/env python3
"""Collect the full persisted terminal-state snapshot of one Consul registry.

Usage:
    state_probe.py <base_url> <out.json> [--acl acl-on|acl-off] [--wait-seconds 60]

This probes the registry *directly* (never through the recording proxy and
never through the SDK client). The HTTP endpoints below read the server's
backing state store (Raft/FSM/embedded DB) rather than a client-side cache, so
the snapshot represents what Consul actually persisted. Combined with a
pre/post-restart comparison in state_diff.py, this also verifies that the state
survived a restart instead of living only in memory.

No field filtering or normalization is performed on captured rows: every raw
response is kept verbatim (status + parsed JSON or raw text). Health
diagnostics and scope counters are recorded separately so an empty or broken
capture is never mistaken for parity.

Advisory/report-only: never affects any gate result.
"""
from __future__ import annotations

import argparse
import json
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SCHEMA_VERSION = 1
REQUEST_TIMEOUT = 10.0
DEFAULT_NAME_PREFIX = "sdkdiff-"
DEFAULT_KEY_PREFIX = "sdkdiff/"
DEFAULT_NODE_NAME = "c1"

# Upstream Consul 2.1.1 registers GET /v1/config/ (NOT bare /v1/config, which
# is PUT-only and returns 405; agent/http_register.go). Listing requires a
# kind; `service-defaults` is created by the curated scenario and therefore
# required, while other OSS kinds are best-effort.
REQUIRED_CONFIG_KINDS = ("service-defaults",)
OPTIONAL_CONFIG_KINDS = (
    "proxy-defaults", "mesh", "service-router", "service-splitter",
    "service-resolver", "ingress-gateway", "terminating-gateway",
    "service-intentions", "exported-services",
)


def http_get(
    base_url: str,
    path: str,
    params: dict[str, str] | None = None,
    token: str = "",
) -> dict[str, Any]:
    """Perform one GET and return {status, body}; never raise on HTTP errors."""
    query = urllib.parse.urlencode(params or {})
    url = base_url.rstrip("/") + path + (f"?{query}" if query else "")
    headers = {"Accept": "application/json"}
    if token:
        headers["X-Consul-Token"] = token
    req = urllib.request.Request(url, headers=headers, method="GET")
    try:
        with urllib.request.urlopen(req, timeout=REQUEST_TIMEOUT) as resp:
            raw = resp.read()
            status = int(resp.status)
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        status = int(exc.code)
    except Exception as exc:
        return {"status": 0, "body": None, "error": f"{type(exc).__name__}: {exc}"}

    text = raw.decode("utf-8", errors="replace")
    try:
        body: Any = json.loads(text)
    except json.JSONDecodeError:
        body = text
    return {"status": status, "body": body}


def record_error(health: dict[str, Any], endpoint: str, detail: str) -> None:
    health["errors"].append({"endpoint": endpoint, "detail": detail})


def scope_note(health: dict[str, Any], entity: str, skipped: int, sample: str) -> None:
    health["scope"]["skipped_by_entity"][entity] = (
        health["scope"]["skipped_by_entity"].get(entity, 0) + skipped
    )
    samples = health["scope"]["skipped_samples"]
    if sample and len(samples) < 5:
        samples.append(sample)


def wait_ready(base_url: str, wait_seconds: int, health: dict[str, Any], token: str) -> None:
    """Wait until Raft leader election completes, so slow boot is not a false gap."""
    deadline = time.monotonic() + wait_seconds
    last = ""
    while True:
        resp = http_get(base_url, "/v1/status/leader", token=token)
        body = resp.get("body")
        if resp.get("status") == 200 and isinstance(body, str) and body.strip():
            return
        last = f"status={resp.get('status')} error={resp.get('error', '')} body={body!r}"
        if time.monotonic() >= deadline:
            record_error(health, "readiness", f"registry not ready after {wait_seconds}s: {last}")
            return
        time.sleep(2)


def filter_kv(rows: Any, key_prefix: str, health: dict[str, Any]) -> list[Any]:
    if not isinstance(rows, list):
        return []
    kept: list[Any] = []
    skipped = 0
    sample = ""
    for row in rows:
        key = str(row.get("Key") or "") if isinstance(row, dict) else ""
        if key_prefix and not key.startswith(key_prefix):
            skipped += 1
            if not sample and key:
                sample = f"kv:{key}"
            continue
        kept.append(row)
    scope_note(health, "kv", skipped, sample)
    return kept


def filter_named(
    rows: Any,
    entity: str,
    name_prefix: str,
    health: dict[str, Any],
    keys: tuple[str, ...] = ("Name",),
) -> list[Any]:
    """Filter a list or dict of named records by any of `keys`."""
    if isinstance(rows, dict):
        items = [{"Key": k, **(v if isinstance(v, dict) else {"Value": v})} for k, v in rows.items()]
    elif isinstance(rows, list):
        items = rows
    else:
        return []
    kept: list[Any] = []
    skipped = 0
    sample = ""
    for row in items:
        names = [str(row.get(k) or "") for k in keys] if isinstance(row, dict) else []
        if name_prefix and not any(n.startswith(name_prefix) for n in names):
            skipped += 1
            if not sample and any(names):
                sample = f"{entity}:{next(n for n in names if n)}"
            continue
        kept.append(row)
    scope_note(health, entity, skipped, sample)
    return kept


def probe_endpoint(
    base_url: str,
    path: str,
    entity: str,
    health: dict[str, Any],
    token: str,
    params: dict[str, str] | None = None,
    allow_empty_404: bool = False,
) -> dict[str, Any] | None:
    resp = http_get(base_url, path, params, token=token)
    if allow_empty_404 and resp.get("status") == 404:
        health["scope"]["tolerated_empty"].append({
            "endpoint": path, "status": 404, "body": str(resp.get("body"))[:160],
        })
        return {"status": 200, "body": []}
    if resp.get("status") != 200:
        record_error(
            health, path,
            f"status={resp.get('status')} error={resp.get('error', '')} body={resp.get('body')!r}",
        )
        return None
    return resp


def collect(
    base_url: str,
    wait_seconds: int,
    acl: str,
    token: str,
    name_prefix: str,
    key_prefix: str,
    node_name: str,
    expect_min_kv: int,
) -> dict[str, Any]:
    health: dict[str, Any] = {
        "errors": [],
        "counts": {},
        "scope": {
            "acl": acl,
            "name_prefix": name_prefix,
            "key_prefix": key_prefix,
            "node_name": node_name,
            "skipped_by_entity": {},
            "skipped_samples": [],
            "skipped_endpoints": [],
            "tolerated_empty": [],
        },
    }
    wait_ready(base_url, wait_seconds, health, token)
    entities: dict[str, Any] = {}

    # 1. KV store (Raft-persisted state store).
    # Upstream Consul answers 404 on an empty KV recurse; record it as an
    # tolerated empty projection rather than a probe error.
    resp = probe_endpoint(base_url, "/v1/kv/", "kv", health, token, {"recurse": ""},
                          allow_empty_404=True)
    entities["kv"] = filter_kv(resp.get("body") if resp else None, key_prefix, health)

    # 2. Sessions (Raft-persisted state store).
    resp = probe_endpoint(base_url, "/v1/session/list", "sessions", health, token)
    entities["sessions"] = filter_named(resp.get("body") if resp else None, "sessions", name_prefix, health)

    # 3. Config entries and Connect intentions (Raft-persisted state store).
    config_entries: list[Any] = []
    for kind in REQUIRED_CONFIG_KINDS:
        resp = probe_endpoint(base_url, f"/v1/config/{kind}", "config_entries", health, token)
        if resp and isinstance(resp.get("body"), list):
            config_entries.extend(filter_named(resp["body"], "config_entries", name_prefix, health, ("Name",)))
    for kind in OPTIONAL_CONFIG_KINDS:
        path = f"/v1/config/{kind}"
        resp = http_get(base_url, path, token=token)
        if resp.get("status") == 200 and isinstance(resp.get("body"), list):
            config_entries.extend(filter_named(resp["body"], "config_entries", name_prefix, health, ("Name",)))
        else:
            health["scope"]["skipped_endpoints"].append(path)
    entities["config_entries"] = config_entries

    resp = probe_endpoint(base_url, "/v1/connect/intentions", "intentions", health, token)
    entities["intentions"] = filter_named(
        resp.get("body") if resp else None, "intentions", name_prefix, health,
        ("SourceName", "DestinationName", "Name"),
    )

    # 4. ACL objects (only meaningful under ACL-on; management token required).
    acl_specs = (
        ("acl_policies", "/v1/acl/policies", ("Name",)),
        ("acl_tokens", "/v1/acl/tokens", ("Name", "Description")),
        ("acl_roles", "/v1/acl/roles", ("Name",)),
        ("acl_binding_rules", "/v1/acl/binding-rules", ("BindName", "Description")),
    )
    for entity, path, keys in acl_specs:
        if acl != "acl-on":
            entities[entity] = []
            health["scope"]["skipped_endpoints"].append(path)
            continue
        resp = probe_endpoint(base_url, path, entity, health, token)
        entities[entity] = filter_named(resp.get("body") if resp else None, entity, name_prefix, health, keys)

    # 5. Catalog snapshot (Raft-persisted catalog projection).
    resp = probe_endpoint(base_url, "/v1/catalog/services", "catalog_services", health, token)
    entities["catalog_services"] = filter_named(
        resp.get("body") if resp else None, "catalog_services", name_prefix, health, ("Key",),
    )
    resp = probe_endpoint(base_url, "/v1/catalog/nodes", "catalog_nodes", health, token)
    entities["catalog_nodes"] = filter_named(
        resp.get("body") if resp else None, "catalog_nodes", node_name, health, ("Node",),
    )

    # 6. Agent-local registrations (runtime projection; excluded from restart
    #    consistency like Nacos naming instances, but still diffed A/B).
    resp = probe_endpoint(base_url, "/v1/agent/services", "agent_services", health, token)
    entities["agent_services"] = filter_named(
        resp.get("body") if resp else None, "agent_services", name_prefix, health,
        ("ID", "Service", "Key"),
    )
    resp = probe_endpoint(base_url, "/v1/agent/checks", "agent_checks", health, token)
    entities["agent_checks"] = filter_named(
        resp.get("body") if resp else None, "agent_checks", name_prefix, health,
        ("CheckID", "Name", "ServiceID", "Key"),
    )

    for name, items in entities.items():
        health["counts"][name] = len(items)
    if len(entities["kv"]) < expect_min_kv:
        record_error(
            health,
            "kv",
            f"only {len(entities['kv'])} scoped KV rows captured, expected >= {expect_min_kv}",
        )
    health["STATE_HEALTH"] = "OK" if not health["errors"] else "INCOMPLETE"

    return {
        "schema_version": SCHEMA_VERSION,
        "captured_at": datetime.now(timezone.utc).isoformat(),
        "base_url": base_url,
        "entities": entities,
        "health": health,
    }


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("base_url", help="Direct registry HTTP base URL, e.g. http://127.0.0.1:19224")
    parser.add_argument("out", help="Output snapshot JSON path")
    parser.add_argument("--acl", choices=("acl-off", "acl-on"), default="acl-off")
    parser.add_argument("--token", default="root", help="Management token for ACL-on probes")
    parser.add_argument("--wait-seconds", type=int, default=60)
    parser.add_argument("--name-prefix", default=DEFAULT_NAME_PREFIX)
    parser.add_argument("--key-prefix", default=DEFAULT_KEY_PREFIX)
    parser.add_argument("--node-name", default=DEFAULT_NODE_NAME,
                        help="Compare only the configured agent's catalog node (empty = all nodes).")
    parser.add_argument("--expect-min-kv", type=int, default=1)
    args = parser.parse_args(argv)

    snapshot = collect(
        args.base_url, args.wait_seconds, args.acl,
        args.token if args.acl == "acl-on" else "",
        args.name_prefix, args.key_prefix, args.node_name, args.expect_min_kv,
    )
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(snapshot, sort_keys=True, indent=2, default=str) + "\n")
    print(f"STATE_HEALTH={snapshot['health']['STATE_HEALTH']}")
    print("counts=" + ",".join(f"{k}={v}" for k, v in snapshot["health"]["counts"].items()))
    print("scope_skipped=" + json.dumps(snapshot["health"]["scope"]["skipped_by_entity"], sort_keys=True))
    for err in snapshot["health"]["errors"][:10]:
        print(f"ERROR|{err['endpoint']}|{err['detail']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
