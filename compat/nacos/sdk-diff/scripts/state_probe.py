#!/usr/bin/env python3
"""Collect the full persisted terminal-state snapshot of one Nacos registry.

Usage:
    state_probe.py <base_url> <out.json> [--wait-seconds 60] [--expect-min-configs 1]

This probes the registry *directly* (never through the recording proxy and
never through the SDK client). The v3 admin endpoints read the backing store
(MySQL/Derby/RocksDB) rather than the SDK-facing in-memory cache, so the
snapshot represents what the server actually persisted. Combined with a
pre/post-restart comparison in state_diff.py, this also verifies that the
state really survived a restart instead of living only in memory.

No field filtering or normalization is performed here: every response is kept
verbatim (status + parsed JSON or raw text). Health diagnostics are recorded
separately so an empty or failing capture is never mistaken for parity.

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
PAGE_SIZE = 100
MAX_PAGES = 20
REQUEST_TIMEOUT = 10.0

# Curated scenario dataIds that may have no surviving formal config (deleted
# at the end of a scenario) but must still have their history rows compared.
DEFAULT_HISTORY_DATA_IDS = (
    "sdkdiff-curated-config",
    "sdkdiff-curated-listen",
    "sdkdiff-curated-beta",
    "sdkdiff-curated-metadata",
    "sdkdiff-curated-cas",
    "sdkdiff-curated-clone-src",
    "sdkdiff-curated-clone-dst",
)


def http_get(base_url: str, path: str, params: dict[str, str] | None = None) -> dict[str, Any]:
    """Perform one GET and return {status, body}; never raise on HTTP errors."""
    query = urllib.parse.urlencode(params or {})
    # Both upstream Nacos and batata serve v3 admin APIs under /nacos.
    full_path = path if path.startswith("/nacos/") else "/nacos" + path
    url = base_url.rstrip("/") + full_path + (f"?{query}" if query else "")
    req = urllib.request.Request(url, method="GET")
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


def result_data(resp: dict[str, Any]) -> Any:
    """Unwrap Nacos Result<T> envelope; return None on non-200 or non-success."""
    if resp.get("status") != 200:
        return None
    body = resp.get("body")
    if isinstance(body, dict) and "data" in body:
        if "success" in body and body["success"] is False:
            return None
        return body["data"]
    return body


def as_list(value: Any) -> list[Any]:
    if isinstance(value, list):
        return value
    if isinstance(value, dict):
        for key in ("pageItems", "items", "data"):
            if isinstance(value.get(key), list):
                return value[key]
    return []


def record_error(health: dict[str, Any], endpoint: str, detail: str) -> None:
    health["errors"].append({"endpoint": endpoint, "detail": detail})


def fetch_page(
    base_url: str,
    path: str,
    params: dict[str, str],
    health: dict[str, Any],
    label: str,
) -> list[dict[str, Any]]:
    """Fetch all pages of a paginated admin endpoint using bounded pagination."""
    collected: list[dict[str, Any]] = []
    for page_no in range(1, MAX_PAGES + 1):
        query = dict(params)
        query["pageNo"] = str(page_no)
        query["pageSize"] = str(PAGE_SIZE)
        resp = http_get(base_url, path, query)
        data = result_data(resp)
        if data is None:
            record_error(
                health,
                f"{label} pageNo={page_no}",
                f"status={resp.get('status')} error={resp.get('error', '')} body={resp.get('body')!r}",
            )
            break
        items = as_list(data)
        if items and all(isinstance(x, dict) for x in items):
            collected.extend(items)
        elif page_no == 1 and items:
            # Endpoint returns a flat list rather than a Page object.
            collected.extend({"value": x} for x in items)
        total = data.get("totalCount") if isinstance(data, dict) else None
        if not items or (isinstance(total, int) and len(collected) >= total):
            break
    return collected


def config_identity(item: dict[str, Any]) -> tuple[str, str, str]:
    tenant = str(item.get("tenant") or item.get("tenantId") or item.get("namespaceId") or "")
    group = str(item.get("group") or item.get("groupName") or "")
    data_id = str(item.get("dataId") or "")
    # Callers unpack (data_id, group, tenant); keep that order explicit here.
    return data_id, group, tenant


def request_tenant(tenant: str) -> str:
    """Upstream stores the public namespace as empty tenant_id.

    Admin list endpoints report it back as "public", but detail/history
    lookups need the empty string to match the stored row on both servers.
    Only the request parameter is translated; snapshots keep raw values.
    """
    return "" if tenant in ("public", "") else tenant


def wait_ready(base_url: str, wait_seconds: int, health: dict[str, Any]) -> None:
    """Wait until the admin plane responds, so a slow start is not a false gap."""
    deadline = time.monotonic() + wait_seconds
    probe = "/v3/admin/cs/config/list"
    last = ""
    while True:
        resp = http_get(base_url, probe, {"pageNo": "1", "pageSize": "1", "search": "blur"})
        if resp.get("status") == 200 and isinstance(resp.get("body"), dict):
            return
        last = f"status={resp.get('status')} error={resp.get('error', '')}"
        if time.monotonic() >= deadline:
            record_error(health, "readiness", f"admin plane not ready after {wait_seconds}s: {last}")
            return
        time.sleep(2)


def collect(
    base_url: str,
    wait_seconds: int,
    expect_min_configs: int,
    config_prefix: str,
    history_data_ids: tuple[str, ...],
) -> dict[str, Any]:
    health: dict[str, Any] = {"errors": [], "counts": {}, "scope": {"config_prefix": config_prefix, "skipped_configs": 0, "skipped_samples": []}}
    wait_ready(base_url, wait_seconds, health)
    entities: dict[str, Any] = {
        "namespaces": [],
        "configs": [],
        "history": [],
        "gray_beta": [],
        "services": [],
        "instances": [],
    }

    # 1. Namespaces (raw rows), so config and naming scans know their scope.
    ns_resp = http_get(base_url, "/v3/admin/core/namespace/list", {"pageNo": "1", "pageSize": str(PAGE_SIZE)})
    ns_data = result_data(ns_resp)
    if ns_data is None:
        record_error(health, "/v3/admin/core/namespace/list", f"status={ns_resp.get('status')} {ns_resp.get('error', '')}")
    else:
        entities["namespaces"] = as_list(ns_data)
    namespace_ids = {"public", ""}
    for row in entities["namespaces"]:
        if isinstance(row, dict):
            for key in ("namespaceId", "namespace", "id"):
                val = row.get(key)
                if isinstance(val, str) and val:
                    namespace_ids.add(val)
                    break

    # 2. Formal configs: list + full detail (content, srcUser, srcIp, tags...).
    seen_configs: set[tuple[str, str, str]] = set()
    for ns in sorted(namespace_ids):
        list_params = {"search": "blur", "namespaceId": ns}
        if config_prefix:
            # Upstream generateLikeArgument and batata escape_sql_like_pattern
            # both translate `*` into SQL LIKE `%`; a bare prefix without `*`
            # is treated as an exact match by upstream.
            list_params["dataId"] = config_prefix + "*"
        basics = fetch_page(
            base_url,
            "/v3/admin/cs/config/list",
            list_params,
            health,
            f"configs[namespaceId={ns}]",
        )
        for basic in basics:
            ident = config_identity(basic)
            if ident in seen_configs:
                continue
            seen_configs.add(ident)
            data_id, group, tenant = ident
            if config_prefix and not data_id.startswith(config_prefix):
                health["scope"]["skipped_configs"] += 1
                samples = health["scope"]["skipped_samples"]
                if len(samples) < 5:
                    samples.append(f"{tenant}|{group}|{data_id}")
                continue
            detail = http_get(
                base_url,
                "/v3/admin/cs/config",
                {"dataId": data_id, "groupName": group, "namespaceId": request_tenant(tenant)},
            )
            if detail.get("status") != 200:
                record_error(
                    health,
                    f"/v3/admin/cs/config?{data_id}|{group}|{tenant}",
                    f"status={detail.get('status')} {detail.get('error', '')}",
                )
            entities["configs"].append({"basic": basic, "detail": result_data(detail) or detail})

    # History and beta endpoints require an exact dataId, so include both the
    # surviving scenario configs and the curated dataIds deleted by scenarios.
    probe_keys: set[tuple[str, str, str]] = set()
    for entry in entities["configs"]:
        data_id, group, tenant = config_identity(entry["basic"])
        if data_id and group:
            probe_keys.add((data_id, group, tenant))
    for data_id in history_data_ids:
        probe_keys.add((data_id, "DEFAULT_GROUP", "public"))

    # 3. Config history: list + full detail for every historical row.
    seen_history: set[tuple[str, str, str, str]] = set()
    for data_id, group, tenant in sorted(probe_keys):
        req_tenant = request_tenant(tenant)
        basics = fetch_page(
            base_url,
            "/v3/admin/cs/history/list",
            {"dataId": data_id, "groupName": group, "namespaceId": req_tenant},
            health,
            f"history[{tenant}|{group}|{data_id}]",
        )
        for item in basics:
            # Upstream ConfigHistoryRowMapper maps `nid` into `id`, which the
            # detail endpoint accepts back as the `nid` query parameter.
            nid = str(item.get("id") or item.get("nid") or "")
            dedup = (tenant, group, data_id, nid)
            if dedup in seen_history:
                continue
            seen_history.add(dedup)
            detail = http_get(
                base_url,
                "/v3/admin/cs/history",
                {
                    "dataId": data_id,
                    "groupName": group,
                    "namespaceId": req_tenant,
                    "nid": nid,
                },
            )
            if detail.get("status") != 200:
                record_error(
                    health,
                    f"/v3/admin/cs/history?{data_id}|{group}|{nid}",
                    f"status={detail.get('status')} {detail.get('error', '')}",
                )
            entities["history"].append({"basic": item, "detail": result_data(detail) or detail})

    # 4. Beta/gray rows reachable from the probed config keys. Record raw
    #    responses (including 404) so one-sided beta persistence is never hidden.
    for data_id, group, tenant in sorted(probe_keys):
        resp = http_get(
            base_url,
            "/v3/admin/cs/config/beta",
            {"dataId": data_id, "groupName": group, "namespaceId": request_tenant(tenant)},
        )
        entities["gray_beta"].append({
            "key": {"tenant": tenant, "group": group, "dataId": data_id},
            "response": {"status": resp.get("status"), "body": resp.get("body"), "error": resp.get("error")},
        })

    # 5. Naming services and their persisted instances.
    for ns in sorted(namespace_ids):
        svc_data = result_data(http_get(base_url, "/v3/admin/ns/service/list", {"namespaceId": ns}))
        if svc_data is None:
            # Empty namespace may legitimately return an error on one side;
            # only flag if the public namespace fails.
            if ns == "public":
                record_error(health, f"/v3/admin/ns/service/list[namespaceId={ns}]", "no result data")
            continue
        for svc in as_list(svc_data):
            name = svc if isinstance(svc, str) else (svc.get("name") if isinstance(svc, dict) else None)
            if not isinstance(name, str) or not name:
                continue
            group_name, service_name = name.split("@@", 1) if "@@" in name else ("DEFAULT_GROUP", name)
            entities["services"].append({"namespaceId": ns, "name": name})
            inst_resp = http_get(
                base_url,
                "/v3/admin/ns/instance/list",
                {
                    "namespaceId": ns,
                    "groupName": group_name,
                    "serviceName": service_name,
                },
            )
            if inst_resp.get("status") != 200:
                record_error(
                    health,
                    f"/v3/admin/ns/instance/list?{ns}|{name}",
                    f"status={inst_resp.get('status')} {inst_resp.get('error', '')}",
                )
            entities["instances"].append({
                "key": {"namespaceId": ns, "name": name},
                "response": {"status": inst_resp.get("status"), "body": result_data(inst_resp)},
            })

    for name, items in entities.items():
        health["counts"][name] = len(items)
    if len(entities["configs"]) < expect_min_configs:
        record_error(
            health,
            "configs",
            f"only {len(entities['configs'])} configs captured, expected >= {expect_min_configs}",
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
    parser.add_argument("base_url", help="Direct registry HTTP base URL, e.g. http://127.0.0.1:18948")
    parser.add_argument("out", help="Output snapshot JSON path")
    parser.add_argument("--wait-seconds", type=int, default=60)
    parser.add_argument("--expect-min-configs", type=int, default=1)
    parser.add_argument(
        "--config-prefix", default="sdkdiff-",
        help="Compare only scenario-owned dataIds with this prefix (empty = all configs).",
    )
    parser.add_argument(
        "--history-data-ids", default=",".join(DEFAULT_HISTORY_DATA_IDS),
        help="Comma-separated exact dataIds whose history/beta rows are probed even after config deletion.",
    )
    args = parser.parse_args(argv)
    history_ids = tuple(x for x in args.history_data_ids.split(",") if x)

    snapshot = collect(
        args.base_url, args.wait_seconds, args.expect_min_configs,
        args.config_prefix, history_ids,
    )
    out = Path(args.out)
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(snapshot, sort_keys=True, indent=2, default=str) + "\n")
    print(f"STATE_HEALTH={snapshot['health']['STATE_HEALTH']}")
    print("counts=" + ",".join(f"{k}={v}" for k, v in snapshot["health"]["counts"].items()))
    print("scope_skipped_configs=" + str(snapshot["health"]["scope"]["skipped_configs"]))
    for err in snapshot["health"]["errors"][:10]:
        print(f"ERROR|{err['endpoint']}|{err['detail']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
