#!/usr/bin/env python3
"""Collect the full persisted terminal-state snapshot of one Apollo side.

Usage:
    state_probe.py <config_url> <admin_url> <out.json> [--wait-seconds 60]

This probes the servers *directly* (never through the recording proxy and
never through the Apollo SDK cache). The adminservice GET endpoints read the
backing store (MySQL on upstream Apollo 3.1.0, embedded/SQL on batata), so
the snapshot represents what the server actually persisted. Combined with a
pre/post-restart comparison in state_diff.py, this also proves the state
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
APP_PREFIX = "sdkdiff-"
CURATED_APP = "sdkdiff-app"
# Curated cluster/namespace names created by state_scenarios.py on every side.
KEEP_CLUSTERS = {"default", "sdkdiff-cluster"}
KEEP_NAMESPACES = {"application", "sdkdiff-ns"}

ENTITIES = (
    "apps", "appnamespaces", "clusters", "namespaces", "items", "deleted_items",
    "commits", "releases", "active_releases", "latest_releases",
    "release_histories", "namespace_locks", "branches",
)


def http_get(base_url: str, path: str, params: dict[str, str] | None = None) -> dict[str, Any]:
    """Perform one GET and return {status, body}; never raise on HTTP errors."""
    url = base_url.rstrip("/") + path
    if params:
        url += "?" + urllib.parse.urlencode(params)
    req = urllib.request.Request(url, headers={"Accept": "application/json"}, method="GET")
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
    if sample and len(samples) < 8:
        samples.append(sample)


def wait_ready(config_url: str, admin_url: str, wait_seconds: int, health: dict[str, Any]) -> None:
    """Wait until both direct endpoints answer /health before probing."""
    deadline = time.monotonic() + wait_seconds
    while True:
        c = http_get(config_url, "/health")
        a = http_get(admin_url, "/health")
        if c.get("status") == 200 and a.get("status") == 200:
            return
        last = f"config={c.get('status')} admin={a.get('status')} err={c.get('error','')}/{a.get('error','')}"
        if time.monotonic() >= deadline:
            record_error(health, "readiness", f"not ready after {wait_seconds}s: {last}")
            return
        time.sleep(2)


def fetch(
    admin_url: str,
    path: str,
    entity: str,
    health: dict[str, Any],
    entities: dict[str, list[Any]],
    *,
    allow_empty: bool = False,
    allow_empty_404: bool = False,
    keep: Any = None,
    params: dict[str, str] | None = None,
) -> list[Any]:
    """Fetch one DB-backed admin endpoint and append verbatim rows to `entity`.

    `keep` is an optional predicate on raw rows; skipped rows are counted in
    STATE_HEALTH.scope rather than silently discarded. Optional empty
    projections (commit/active release/lock/branch) may answer 404 or null
    instead of `[]` on one implementation; those responses are recorded in
    scope.tolerated_empty as evidence, never hidden.
    """
    resp = http_get(admin_url, path, params)
    health["probed_endpoints"].append({"path": path, "status": resp.get("status")})
    body = resp.get("body")
    if resp.get("status") == 404 and allow_empty_404:
        health["scope"]["tolerated_empty"].append(
            {"endpoint": path, "status": 404, "body": str(body)[:160]}
        )
        return []
    if resp.get("status") != 200:
        record_error(
            health, path,
            f"status={resp.get('status')} error={resp.get('error','')} body={str(body)[:300]}",
        )
        return []
    if body is None or body == "":
        if allow_empty:
            health["scope"]["tolerated_empty"].append(
                {"endpoint": path, "status": 200, "body": str(body)[:160]}
            )
        else:
            record_error(health, path, "empty body")
        return []
    rows = body if isinstance(body, list) else [body]
    kept: list[Any] = []
    skipped = 0
    sample = ""
    for row in rows:
        if keep is not None and not keep(row):
            skipped += 1
            if not sample:
                sample = str(row)[:160]
            continue
        kept.append(row)
    if skipped:
        scope_note(health, entity, skipped, sample)
    entities[entity].extend(kept)
    return kept


def probe(config_url: str, admin_url: str, wait_seconds: int,
          full_suite: bool = False) -> dict[str, Any]:
    health: dict[str, Any] = {
        "STATE_HEALTH": "INCOMPLETE",
        "captured_at_utc": datetime.now(timezone.utc).isoformat(),
        "schema_version": SCHEMA_VERSION,
        "base_urls": {"config": config_url, "admin": admin_url},
        "scope": {
            "app_prefix": APP_PREFIX,
            "keep_clusters": sorted(KEEP_CLUSTERS),
            "keep_namespaces": sorted(KEEP_NAMESPACES),
            "skipped_by_entity": {},
            "skipped_samples": [],
            "tolerated_empty": [],
        },
        "probed_endpoints": [],
        "errors": [],
    }
    entities: dict[str, list[Any]] = {name: [] for name in ENTITIES}
    wait_ready(config_url, admin_url, wait_seconds, health)

    if full_suite:
        # No fixed identity filter: walk every app page from the backing store
        # so the entire SDK-suite persisted state is captured verbatim.
        apps: list[Any] = []
        page = 0
        while True:
            batch = fetch(
                admin_url, "/apps", "apps", health, entities,
                params={"page": str(page), "size": "500"},
            )
            if not isinstance(batch, list) or not batch:
                break
            apps.extend(batch)
            if len(batch) < 500:
                break
            page += 1
    else:
        # Query the curated app directly: upstream `/apps` is pageable and defaults
        # to a small page size, which truncates `sdkdiff-app` behind the random
        # `test-app-*` apps created by the Java suite.
        app_path = f"/apps/{urllib.parse.quote(CURATED_APP, safe='')}"
        apps = fetch(
            admin_url, app_path, "apps", health, entities,
            keep=lambda r: isinstance(r, dict) and str(r.get("appId") or "").startswith(APP_PREFIX),
        )
        if not apps:
            record_error(health, app_path, f"curated app {CURATED_APP!r} missing from backing store")

    for app in apps:
        if not isinstance(app, dict):
            continue
        app_id = str(app.get("appId") or "")
        q = urllib.parse.quote
        fetch(
            admin_url, f"/apps/{q(app_id, safe='')}/appnamespaces", "appnamespaces", health, entities,
            keep=(None if full_suite else lambda r, aid=app_id: (
                isinstance(r, dict) and str(r.get("appId") or aid) == aid
                and str(r.get("name") or "").startswith(APP_PREFIX)
            )),
        )
        clusters = fetch(
            admin_url, f"/apps/{q(app_id, safe='')}/clusters", "clusters", health, entities,
            keep=(None if full_suite else lambda r: (
                isinstance(r, dict) and str(r.get("name") or "") in KEEP_CLUSTERS
            )),
        )
        for cluster in clusters:
            if not isinstance(cluster, dict):
                continue
            cname = str(cluster.get("name") or "")
            cq = urllib.parse.quote(cname, safe="")
            base = f"/apps/{q(app_id, safe='')}/clusters/{cq}/namespaces"
            namespaces = fetch(
                admin_url, base, "namespaces", health, entities,
                keep=(None if full_suite else lambda r: (
                    isinstance(r, dict) and str(r.get("namespaceName") or r.get("name") or "") in KEEP_NAMESPACES
                )),
            )
            for ns in namespaces:
                ns_name = ""
                if isinstance(ns, dict):
                    ns_name = str(ns.get("namespaceName") or ns.get("name") or "")
                if not ns_name:
                    continue
                nq = urllib.parse.quote(ns_name, safe="")
                ns_base = f"{base}/{nq}"
                fetch(admin_url, f"{ns_base}/items", "items", health, entities)
                fetch(admin_url, f"{ns_base}/items/deleted", "deleted_items", health, entities,
                      allow_empty=True, allow_empty_404=True)
                fetch(admin_url, f"{ns_base}/commit", "commits", health, entities,
                      allow_empty=True, allow_empty_404=True)
                fetch(admin_url, f"{ns_base}/releases/all", "releases", health, entities)
                fetch(admin_url, f"{ns_base}/releases/active", "active_releases", health,
                      entities, allow_empty=True, allow_empty_404=True)
                fetch(admin_url, f"{ns_base}/releases/latest", "latest_releases", health,
                      entities, allow_empty=True, allow_empty_404=True)
                fetch(admin_url, f"{ns_base}/releases/histories", "release_histories", health,
                      entities, allow_empty=True, allow_empty_404=True)
                fetch(admin_url, f"{ns_base}/lock", "namespace_locks", health,
                      entities, allow_empty=True, allow_empty_404=True)
                fetch(admin_url, f"{ns_base}/branches", "branches", health,
                      entities, allow_empty=True, allow_empty_404=True)

    health["STATE_HEALTH"] = "OK" if not health["errors"] else "INCOMPLETE"
    return {"schema_version": SCHEMA_VERSION, "health": health, "entities": entities}


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config_url")
    parser.add_argument("admin_url")
    parser.add_argument("out_json")
    parser.add_argument("--wait-seconds", type=int, default=60)
    parser.add_argument("--full-suite", action="store_true",
                        help="probe every app/cluster/namespace (no curated identity filter)")
    args = parser.parse_args(argv[1:])
    snapshot = probe(args.config_url, args.admin_url, args.wait_seconds, args.full_suite)
    out = Path(args.out_json)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(snapshot, indent=2, sort_keys=True, default=str) + "\n")
    health = snapshot["health"]
    print(f"STATE_HEALTH={health['STATE_HEALTH']} apps={len(snapshot['entities']['apps'])} "
          f"errors={len(health['errors'])} endpoints={len(health['probed_endpoints'])}")
    for err in health["errors"][:10]:
        print(f"  ERROR {err['endpoint']}: {err['detail']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
