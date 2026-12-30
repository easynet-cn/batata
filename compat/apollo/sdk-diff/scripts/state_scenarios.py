#!/usr/bin/env python3
"""Curated deterministic state scenarios for the Apollo persisted-state A/B.

Usage:
    state_scenarios.py <proxy_base_url> <out.log>

Runs a fixed sequence of Apollo OpenAPI/admin calls through the same dumb
recording proxy used by the Java SDK suite. All identities are fixed (`sdkdiff-`)
so the persisted terminal state of two independent A/B runs can be compared
directly by state_probe.py / state_diff.py, without normalizing generated IDs.

The driver only speaks standard HTTP; no Java/Maven runtime is needed on the
host. Advisory/report-only: never affects any gate result.
"""
from __future__ import annotations

import json
import sys
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any

APP = "sdkdiff-app"
NS = "sdkdiff-ns"
CLUSTER = "sdkdiff-cluster"
OPERATOR = "test"
TOKEN = "admin"
ENV = "DEV"
DEFAULT_CLUSTER = "default"
REQUEST_TIMEOUT = 15.0

NS_BASE = f"/openapi/v1/envs/{ENV}/apps/{APP}/clusters/{DEFAULT_CLUSTER}/namespaces/{NS}"


def request(method: str, url: str, payload: Any = None) -> tuple[int, Any]:
    data = None
    headers = {"Authorization": TOKEN, "Accept": "application/json"}
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(url, data=data, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=REQUEST_TIMEOUT) as resp:
            raw = resp.read()
            status = int(resp.status)
    except urllib.error.HTTPError as exc:
        raw = exc.read()
        status = int(exc.code)
    except Exception as exc:
        return 0, f"{type(exc).__name__}: {exc}"
    text = raw.decode("utf-8", errors="replace")
    try:
        return status, json.loads(text)
    except json.JSONDecodeError:
        return status, text


def compact(value: Any, limit: int = 300) -> str:
    try:
        text = json.dumps(value, sort_keys=True, separators=(",", ":"), default=str)
    except Exception:
        text = str(value)
    return text if len(text) <= limit else text[: limit - 3] + "..."


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    base = argv[1].rstrip("/")
    out = Path(argv[2])
    out.parent.mkdir(parents=True, exist_ok=True)

    steps: list[tuple[str, str, str, Any]] = [
        (
            "create-app", "POST", "/openapi/v1/apps",
            {
                "app": {
                    "appId": APP, "name": "SDK Diff App", "orgId": "TEST",
                    "orgName": "Test Org", "ownerName": OPERATOR,
                    "ownerEmail": "test@example.com",
                    "dataChangeCreatedBy": OPERATOR,
                },
                "admins": [OPERATOR],
                "assignAppRoleToSelf": True,
            },
        ),
        (
            "create-namespace", "POST", f"/openapi/v1/apps/{APP}/appnamespaces",
            {
                "appId": APP, "name": NS, "format": "properties",
                "isPublic": False, "dataChangeCreatedBy": OPERATOR,
            },
        ),
        (
            "create-cluster", "POST", f"/openapi/v1/envs/{ENV}/apps/{APP}/clusters",
            {"appId": APP, "name": CLUSTER, "dataChangeCreatedBy": OPERATOR},
        ),
        (
            "create-item-k1", "POST", f"{NS_BASE}/items",
            {"key": "sdkdiff.k1", "value": "v1", "comment": "curated",
             "dataChangeCreatedBy": OPERATOR},
        ),
        (
            "create-item-k2", "POST", f"{NS_BASE}/items",
            {"key": "sdkdiff.k2", "value": "v2", "comment": "curated",
             "dataChangeCreatedBy": OPERATOR},
        ),
        (
            "create-item-k3", "POST", f"{NS_BASE}/items",
            {"key": "sdkdiff.k3", "value": "v3", "comment": "curated",
             "dataChangeCreatedBy": OPERATOR},
        ),
        (
            "update-item-k1", "PUT", f"{NS_BASE}/items/sdkdiff.k1",
            {"key": "sdkdiff.k1", "value": "v1-updated", "comment": "curated update",
             "dataChangeLastModifiedBy": OPERATOR},
        ),
        (
            "publish-release-1", "POST", f"{NS_BASE}/releases",
            {"releaseTitle": "sdkdiff-release-1", "releaseComment": "curated 1",
             "releasedBy": OPERATOR, "emergencyPublish": False},
        ),
        (
            "delete-item-k3", "DELETE",
            f"{NS_BASE}/items/sdkdiff.k3?operator={urllib.parse.quote(OPERATOR)}",
            None,
        ),
        (
            "publish-release-2", "POST", f"{NS_BASE}/releases",
            {"releaseTitle": "sdkdiff-release-2", "releaseComment": "curated 2",
             "releasedBy": OPERATOR, "emergencyPublish": False},
        ),
    ]

    lines: list[str] = []
    passed = 0
    for name, method, path, payload in steps:
        status, body = request(method, base + path, payload)
        ok = 200 <= status < 300
        passed += int(ok)
        line = f"SCENARIO {name} {method} {path} status={status} {'PASS' if ok else 'FAIL'}"
        if not ok:
            line += f" body={compact(body)}"
        lines.append(line)
        print(line, flush=True)
    summary = f"SUMMARY total={len(steps)} passed={passed} failed={len(steps) - passed}"
    lines.append(summary)
    print(summary, flush=True)
    out.write_text("\n".join(lines) + "\n")
    return 0 if passed == len(steps) else 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
