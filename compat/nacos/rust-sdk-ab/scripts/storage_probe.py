#!/usr/bin/env python3
"""Write-then-read actual storage probe for one Nacos-compatible server.

Usage:
    storage_probe.py --addr 127.0.0.1:19148 --side baseline --out <report_dir>/<side>

Unlike the E2E suites (which assert HTTP/gRPC responses), this probe verifies
what was actually persisted: config content/md5/type, namespace records, and
naming service/instance state. It also records convergence latency per write,
so upstream read-after-write lag is measured rather than assumed.

Advisory only: never affects a gate.
"""
from __future__ import annotations

import argparse
import json
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

PREFIX = "rust-sdk-storage-probe"


class Client:
    def __init__(self, addr: str, context_path: str, username: str, password: str):
        self.base = f"http://{addr}{context_path}"
        self.token = ""
        body = urllib.parse.urlencode({"username": username, "password": password}).encode()
        req = urllib.request.Request(
            self.base + "/v3/auth/user/login",
            data=body,
            headers={"Content-Type": "application/x-www-form-urlencoded"},
            method="POST",
        )
        with urllib.request.urlopen(req, timeout=15) as resp:
            data = json.loads(resp.read().decode())
        self.token = data.get("accessToken") or data.get("data", {}).get("accessToken", "")
        if not self.token:
            raise RuntimeError(f"login failed: {data}")

    def call(self, method: str, path: str, params=None, form=None):
        q = dict(params or {})
        if self.token:
            q["accessToken"] = self.token
        url = self.base + path + ("?" + urllib.parse.urlencode(q) if q else "")
        headers = {}
        data = None
        if form is not None:
            headers["Content-Type"] = "application/x-www-form-urlencoded"
            data = urllib.parse.urlencode(form).encode()
        req = urllib.request.Request(url, data=data, headers=headers, method=method)
        try:
            with urllib.request.urlopen(req, timeout=15) as resp:
                raw = resp.read().decode()
                return resp.status, raw
        except urllib.error.HTTPError as exc:
            return exc.code, exc.read().decode()

    def json(self, method: str, path: str, params=None, form=None):
        status, raw = self.call(method, path, params, form)
        try:
            parsed = json.loads(raw)
        except json.JSONDecodeError:
            parsed = {"raw": raw[:500]}
        return status, parsed


def wait_for(label: str, getter, predicate, timeout_s: float = 8.0):
    """Poll until persisted state matches expectation; return (ok, elapsed_ms, detail)."""
    start = time.monotonic()
    detail = None
    while True:
        status, detail = getter()
        if predicate(status, detail):
            return True, int((time.monotonic() - start) * 1000), detail
        if (time.monotonic() - start) >= timeout_s:
            print(f"  [probe-detail] {label}: status={status} detail={str(detail)[:300]}", flush=True)
            return False, int((time.monotonic() - start) * 1000), detail
        time.sleep(0.15)


def unwrap(data):
    if isinstance(data, dict) and "data" in data:
        return data["data"]
    return data


def snapshot_config(client: Client, data_id: str, group: str, tenant: str):
    return client.json(
        "GET",
        "/v3/client/cs/config",
        {"dataId": data_id, "groupName": group, "namespaceId": tenant},
    )


def snapshot_configs_by_namespace(client: Client, tenant: str):
    status, data = client.json("GET", "/v3/admin/cs/history/configs", {"namespaceId": tenant})
    items = unwrap(data)
    if not isinstance(items, list):
        return status, [], []
    md5_null_ids = []
    out = []
    for item in items:
        if isinstance(item, dict) and str(item.get("dataId", "")).startswith(PREFIX):
            # Upstream history/configs returns md5=null in its list DTO even
            # though persisted MD5 is present on the read API; exclude it from
            # persisted-state comparison and record it as a DTO note below.
            if item.get("md5") is None:
                md5_null_ids.append(item.get("dataId"))
            out.append({
                "dataId": item.get("dataId"),
                "groupName": item.get("groupName"),
                "type": item.get("type"),
            })
    return status, sorted(out, key=lambda x: str(x["dataId"])), sorted(md5_null_ids)


def snapshot_namespaces(client: Client):
    status, data = client.json("GET", "/v3/admin/core/namespace/list")
    items = unwrap(data)
    if isinstance(items, dict):
        items = items.get("data", [])
    if not isinstance(items, list):
        return status, []
    out = [
        {"namespace": x.get("namespace"), "namespaceShowName": x.get("namespaceShowName")}
        for x in items
        if isinstance(x, dict) and str(x.get("namespace", "")).startswith(PREFIX)
    ]
    return status, sorted(out, key=lambda x: str(x["namespace"]))


def snapshot_instances(client: Client, service: str):
    status, data = client.json(
        "GET",
        "/v3/admin/ns/instance/list",
        {"namespaceId": "public", "groupName": "DEFAULT_GROUP", "serviceName": service},
    )
    hosts = unwrap(data)
    if isinstance(hosts, dict):
        hosts = hosts.get("hosts", [])
    if not isinstance(hosts, list):
        return status, []
    out = [
        {
            "ip": h.get("ip"),
            "port": h.get("port"),
            "weight": h.get("weight"),
            "healthy": h.get("healthy"),
            "enabled": h.get("enabled"),
            "ephemeral": h.get("ephemeral"),
            "clusterName": h.get("clusterName"),
            "metadata": h.get("metadata"),
        }
        for h in hosts
        if isinstance(h, dict)
    ]
    out.sort(key=lambda x: (str(x["ip"]), int(x["port"] or 0)))
    return status, out


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--addr", required=True)
    parser.add_argument("--side", required=True)
    parser.add_argument("--out", required=True)
    parser.add_argument("--context-path", default="/nacos")
    parser.add_argument("--username", default="nacos")
    parser.add_argument("--password", default="nacos")
    args = parser.parse_args()

    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    client = Client(args.addr, args.context_path, args.username, args.password)
    rows: list[tuple[str, str, int, int, str]] = []

    def record(step: str, ok: bool, elapsed_ms: int, note: str = ""):
        rows.append((step, "OK" if ok else "TIMEOUT", elapsed_ms, note))
        print(f"[{args.side}] {step}: {'OK' if ok else 'TIMEOUT'} {elapsed_ms}ms {note}", flush=True)

    text_id = f"{PREFIX}-text"
    json_id = f"{PREFIX}-json"
    tmp_id = f"{PREFIX}-tmp"
    ns_id = f"{PREFIX}-ns"
    svc = f"{PREFIX}-svc"

    # 1. Publish a text config and verify persisted content via the read API.
    st, _ = client.json(
        "POST",
        "/v3/admin/cs/config",
        form={
            "dataId": text_id,
            "groupName": "DEFAULT_GROUP",
            "namespaceId": "public",
            "content": "storage-probe-v1",
            "type": "text",
        },
    )
    ok, ms, detail = wait_for(
        "config-text",
        lambda: snapshot_config(client, text_id, "DEFAULT_GROUP", "public"),
        lambda s, d: s == 200 and isinstance(unwrap(d), dict) and unwrap(d).get("content") == "storage-probe-v1",
    )
    record("config-publish-text", ok, ms, f"publish_http={st}")

    # 2. Publish JSON config, then update it, verifying the final persisted value.
    client.json(
        "POST",
        "/v3/admin/cs/config",
        form={
            "dataId": json_id,
            "groupName": "DEFAULT_GROUP",
            "namespaceId": "public",
            "content": '{"k":"v1"}',
            "type": "json",
        },
    )
    client.json(
        "POST",
        "/v3/admin/cs/config",
        form={
            "dataId": json_id,
            "groupName": "DEFAULT_GROUP",
            "namespaceId": "public",
            "content": '{"k":"v2"}',
            "type": "json",
        },
    )
    ok, ms, _ = wait_for(
        "config-json",
        lambda: snapshot_config(client, json_id, "DEFAULT_GROUP", "public"),
        lambda s, d: s == 200 and isinstance(unwrap(d), dict) and unwrap(d).get("content") == '{"k":"v2"}',
    )
    record("config-update-json", ok, ms)

    # 3. Publish and delete a config; verify it is gone from actual storage.
    client.json(
        "POST",
        "/v3/admin/cs/config",
        form={
            "dataId": tmp_id,
            "groupName": "DEFAULT_GROUP",
            "namespaceId": "public",
            "content": "to-delete",
            "type": "text",
        },
    )
    wait_for(
        "config-tmp-present",
        lambda: snapshot_config(client, tmp_id, "DEFAULT_GROUP", "public"),
        lambda s, d: s == 200 and isinstance(unwrap(d), dict) and unwrap(d).get("content") == "to-delete",
        timeout_s=5.0,
    )
    client.json(
        "DELETE",
        "/v3/admin/cs/config",
        {"dataId": tmp_id, "groupName": "DEFAULT_GROUP", "namespaceId": "public"},
    )
    ok, ms, _ = wait_for(
        "config-tmp-absent",
        lambda: snapshot_config(client, tmp_id, "DEFAULT_GROUP", "public"),
        lambda s, d: unwrap(d) is None,
    )
    record("config-delete", ok, ms)

    # 4. Namespace create and persisted list check.
    ns_status, ns_body = client.json(
        "POST",
        "/v3/admin/core/namespace",
        form={"namespaceId": ns_id, "namespaceName": "StorageProbe", "namespaceDesc": "probe"},
    )
    print(f"  [probe-detail] namespace-create: status={ns_status} body={str(ns_body)[:300]}", flush=True)
    ok, ms, _ = wait_for(
        "namespace",
        lambda: snapshot_namespaces(client),
        lambda s, d: s == 200 and any(x["namespace"] == ns_id for x in d),
    )
    record("namespace-create", ok, ms)

    # 5. Ephemeral service + two instances; update one weight; deregister the other.
    client.json(
        "POST",
        "/v3/admin/ns/service",
        form={"namespaceId": "public", "groupName": "DEFAULT_GROUP", "serviceName": svc, "ephemeral": "true"},
    )
    for ip, port, weight in [("10.99.0.1", 19001, 1.0), ("10.99.0.2", 19002, 3.0)]:
        client.json(
            "POST",
            "/v3/admin/ns/instance",
            form={
                "namespaceId": "public",
                "groupName": "DEFAULT_GROUP",
                "serviceName": svc,
                "ip": ip,
                "port": port,
                "clusterName": "DEFAULT",
                "ephemeral": "true",
                "weight": weight,
            },
        )
    ok, ms, _ = wait_for(
        "instances",
        lambda: snapshot_instances(client, svc),
        lambda s, d: s == 200 and len(d) == 2,
    )
    record("instance-register-2", ok, ms)

    client.json(
        "PUT",
        "/v3/admin/ns/instance",
        form={
            "namespaceId": "public",
            "groupName": "DEFAULT_GROUP",
            "serviceName": svc,
            "ip": "10.99.0.1",
            "port": 19001,
            "clusterName": "DEFAULT",
            "weight": 7.0,
            "healthy": "true",
            "enabled": "true",
            "ephemeral": "true",
        },
    )
    ok, ms, _ = wait_for(
        "instance-update",
        lambda: snapshot_instances(client, svc),
        lambda s, d: s == 200 and any(x["ip"] == "10.99.0.1" and float(x["weight"] or 0) == 7.0 for x in d),
    )
    record("instance-update-weight", ok, ms)

    client.call(
        "DELETE",
        "/v3/admin/ns/instance",
        {
            "namespaceId": "public",
            "groupName": "DEFAULT_GROUP",
            "serviceName": svc,
            "ip": "10.99.0.2",
            "port": 19002,
            "clusterName": "DEFAULT",
            "ephemeral": "true",
        },
    )
    ok, ms, _ = wait_for(
        "instance-deregister",
        lambda: snapshot_instances(client, svc),
        lambda s, d: s == 200 and len(d) == 1 and d[0]["ip"] == "10.99.0.1",
    )
    record("instance-deregister", ok, ms)

    # Final persisted-state snapshot for cross-side field-level comparison.
    _, cfg_meta, md5_null_ids = snapshot_configs_by_namespace(client, "public")
    cfg_contents = {}
    cfg_md5 = {}
    for data_id in (text_id, json_id):
        st, raw = snapshot_config(client, data_id, "DEFAULT_GROUP", "public")
        detail = (unwrap(raw) or {}) if st == 200 else {}
        cfg_contents[data_id] = detail.get("content")
        cfg_md5[data_id] = detail.get("md5")
    dto_note = (
        "history/configs list DTO omits md5 (null) for " + ",".join(md5_null_ids)
        if md5_null_ids else "history/configs list DTO includes md5"
    )
    _, namespaces = snapshot_namespaces(client)
    _, instances = snapshot_instances(client, svc)

    snapshot = {
        "side": args.side,
        "config_meta": cfg_meta,
        "config_contents": cfg_contents,
        "config_md5": cfg_md5,
        "dto_note": dto_note,
        "namespaces": namespaces,
        "instances": instances,
        "steps": [{"step": s, "status": st, "elapsed_ms": ms, "note": n} for s, st, ms, n in rows],
    }
    (out / "storage-snapshot.json").write_text(json.dumps(snapshot, indent=2, sort_keys=True) + "\n")
    (out / "storage-probe.tsv").write_text(
        "step\tstatus\telapsed_ms\tnote\n"
        + "".join(f"{s}\t{st}\t{ms}\t{n}\n" for s, st, ms, n in rows)
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
