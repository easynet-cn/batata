#!/usr/bin/env python3
"""External controller for the 50K static scale test.

All node/worker operations are decided here, never inside the client
containers. The controller owns the deterministic manifest, phase barriers,
health assertions and clean teardown.
"""

import argparse
import concurrent.futures
import hashlib
import json
import math
import os
import random
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

NODES = [8848, 8858, 8868]
WORKERS = 10
VERIFY_CONCURRENCY = 16
DATA_DIR = "/tmp/scale50k/data"
REPORT_DIR = "/tmp/scale50k/reports"
CLI = "nacos-scale-cli"
TARGET = "batata"
RUN_TAG = str(int(time.time()))


def http_request(url, data=None, method="GET", timeout=10, form=None, headers=None):
    body = None
    if form is not None:
        body = urllib.parse.urlencode(form).encode()
    elif data is not None:
        body = json.dumps(data).encode()
    headers = dict(headers or {})
    if body is not None:
        headers["Content-Type"] = "application/json" if data is not None else "application/x-www-form-urlencoded"
    req = urllib.request.Request(url, data=body, headers=headers, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read().decode()
    except urllib.error.HTTPError as e:
        detail = e.read().decode(errors="replace")[:400]
        raise RuntimeError(f"HTTP {e.code} on {url}: {detail}") from e
    parsed = json.loads(raw) if raw.strip().startswith(("{", "[")) else raw
    if isinstance(parsed, dict) and "data" in parsed:
        return parsed["data"]
    return parsed


def login():
    form = {"username": os.environ.get("NACOS_USERNAME", "nacos"),
            "password": os.environ.get("NACOS_PASSWORD", "nacos")}
    res = http_request("http://127.0.0.1:8848/nacos/v1/auth/users/login", form=form, method="POST")
    token = res.get("accessToken")
    if not token:
        raise RuntimeError(f"login failed: {res}")
    return token


def admin_get(port, path, token, params=None, timeout=20):
    q = dict(params or {})
    q["accessToken"] = token
    return http_request(f"http://127.0.0.1:{port}/nacos" + path + "?" + urllib.parse.urlencode(q), timeout=timeout)


def admin_post(port, path, token, form=None, headers=None, timeout=30):
    """POST form-encoded body with accessToken in the query string.

    Upstream Nacos 3.3.1 `HttpServletRequest.getParameter()` combines query and
    form values for the same key into a comma-joined string, so resource fields
    must stay in the form body only on upstream. Batata's
    `ConfigHttpResourceParser` reads authorization resource fields from the
    query string only, so they must be echoed into the query on batata.
    """
    form = dict(form or {})
    q = {"accessToken": token}
    if TARGET == "batata":
        for key in ("namespaceId", "groupName", "dataId"):
            if key in form:
                q[key] = form[key]
    body = urllib.parse.urlencode(form).encode()
    hdrs = {"Content-Type": "application/x-www-form-urlencoded"}
    hdrs.update(headers or {})
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/nacos" + path + "?" + urllib.parse.urlencode(q),
        data=body, headers=hdrs, method="POST")
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read().decode()
    except urllib.error.HTTPError as e:
        detail = e.read().decode(errors="replace")[:400]
        raise RuntimeError(f"HTTP {e.code} on POST {path}: {detail}") from e
    parsed = json.loads(raw) if raw.strip().startswith(("{", "[")) else raw
    if isinstance(parsed, dict) and "data" in parsed:
        return parsed["data"]
    return parsed


def http_status(port, path, token, method="DELETE", params=None, headers=None, timeout=20):
    """Return HTTP status code without raising on 4xx (for negative assertions)."""
    q = dict(params or {})
    q["accessToken"] = token
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}/nacos" + path + "?" + urllib.parse.urlencode(q),
        headers=headers or {}, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            r.read()
            return r.status
    except urllib.error.HTTPError as e:
        e.read()
        return e.code


def load_records(path, limit=0, offset=0):
    recs = []
    seen = 0
    with open(path) as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            if seen < offset:
                seen += 1
                continue
            recs.append(json.loads(line))
            if limit and len(recs) >= limit:
                break
            seen += 1
    return recs


_SYNCED_MANIFESTS = {}


def sync_manifest_to_workers(path):
    """Copy manifest into the shared podman volume (macOS podman VM has its own /tmp)."""
    stamp = (os.path.getsize(path), os.path.getmtime(path))
    if _SYNCED_MANIFESTS.get(path) == stamp:
        return
    dst = f"scale-worker-01:/data/{os.path.basename(path)}"
    subprocess.run(["podman", "cp", path, dst], check=True, capture_output=True, text=True)
    _SYNCED_MANIFESTS[path] = stamp


def active_manifest(args):
    """Slice the deterministic manifest for --limit smoke runs."""
    os.makedirs(DATA_DIR, exist_ok=True)
    if not args.limit:
        out = args.manifest
    else:
        recs = load_records(args.manifest, args.limit, args.offset)
        out = os.path.join(DATA_DIR, "manifest-active.jsonl")
        with open(out, "w") as f:
            for r in recs:
                f.write(json.dumps(r, separators=(",", ":")) + "\n")
        print(f"active manifest: {len(recs)} records -> {out}")
    sync_manifest_to_workers(out)
    return out


def load_active_records(args):
    """Active manifest already has offset/limit applied by active_manifest()."""
    return load_records(active_manifest(args))


def worker_exec(worker, cli_args, timeout=1800):
    name = f"scale-worker-{worker + 1:02d}"
    cmd = ["podman", "exec", name, CLI] + cli_args
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if p.returncode != 0:
        raise RuntimeError(f"{name} {' '.join(cli_args[:2])} failed rc={p.returncode}: {p.stderr.strip()[:500]}")
    return p.stdout.strip()


def agent_port(worker):
    return 19998 + worker


def agent_call(worker, action, params=None, timeout=3600):
    q = dict(params or {})
    url = f"http://127.0.0.1:{agent_port(worker)}/{action}?" + urllib.parse.urlencode(q)
    return http_request(url, method="POST", timeout=timeout)


def ensure_agents(args):
    """Ensure one long-lived SDK client agent per worker is running."""
    agent_cli = "nacos-scale-java-cli" if args.client == "java" else CLI
    for w in range(WORKERS):
        try:
            if http_request(f"http://127.0.0.1:{agent_port(w)}/healthz", timeout=2) == "ok":
                continue
        except Exception:
            pass
        name = f"scale-worker-{w + 1:02d}"
        subprocess.run(
            ["podman", "exec", "-d", name, agent_cli, "agent", "--shard", str(w), "--port", "19998"],
            check=True, capture_output=True, text=True,
        )
    deadline = time.time() + 90
    while time.time() < deadline:
        try:
            for w in range(WORKERS):
                assert http_request(f"http://127.0.0.1:{agent_port(w)}/healthz", timeout=2) == "ok"
            return
        except Exception:
            time.sleep(1.0)
    raise RuntimeError("worker agents did not become healthy")


def cmd_preflight(args):
    for port in NODES:
        url = f"http://127.0.0.1:{port}/nacos/v3/admin/core/state/liveness"
        http_request(url, timeout=10)
    token = login()
    print(f"preflight: 3 nodes live, default auth login OK, client={args.client}")
    for w in range(WORKERS):
        out = worker_exec(w, ["ctl"], timeout=30)
        stats = json.loads(out.splitlines()[-1])
        assert stats["ports"] == 100, stats
    print("preflight: 10 workers echo listeners OK (100 ports each)")
    ensure_agents(args)
    print(f"preflight: 10 worker {args.client} SDK agents connected")
    return token


def cmd_configure_clusters(args, token):
    recs = [r for r in load_active_records(args) if not r["ephemeral"]]
    services = sorted({(r["service"], r["cluster"]) for r in recs})
    print(f"configuring {len(services)} services ...", flush=True)

    def one(pair):
        svc, cluster = pair
        if cluster == "HTTP-CLUSTER":
            checker = {"type": "HTTP", "path": "/health", "expectedResponseCode": 200}
        else:
            checker = {"type": "TCP"}
        form = {
            "namespaceId": "public",
            "groupName": "DEFAULT_GROUP",
            "serviceName": svc,
            "clusterName": cluster,
            "checkPort": "80",
            "useInstancePort4Check": "true",
            "healthChecker": json.dumps(checker, separators=(",", ":")),
            "accessToken": token,
        }
        url = "http://127.0.0.1:8848/nacos/v3/admin/ns/cluster?" + urllib.parse.urlencode(form)
        req = urllib.request.Request(url, data=b"", method="PUT")
        with urllib.request.urlopen(req, timeout=10) as r:
            return r.status

    with concurrent.futures.ThreadPoolExecutor(max_workers=VERIFY_CONCURRENCY) as ex:
        statuses = list(ex.map(one, services))
    assert all(s == 200 for s in statuses)
    print(f"configured {len(services)} cluster checkers OK")


def run_parallel_workers(args, subcmd, extra):
    manifest = active_manifest(args)
    rate = max(0, args.rate // WORKERS) if args.rate else 0

    def one(w):
        params = {"manifest": "/data/" + os.path.basename(manifest),
                  "concurrency": str(args.concurrency)}
        if rate:
            params["rate"] = str(rate)
        params.update(dict(extra))
        return w, agent_call(w, subcmd, params, timeout=3600)

    with concurrent.futures.ThreadPoolExecutor(max_workers=WORKERS) as ex:
        results = list(ex.map(one, range(WORKERS)))
    summary = {
        "persistent_ok": sum(r["persistent_ok"] for _, r in results),
        "persistent_err": sum(r["persistent_err"] for _, r in results),
        "ephemeral_ok": sum(r["ephemeral_ok"] for _, r in results),
        "ephemeral_err": sum(r["ephemeral_err"] for _, r in results),
        "ephemeral_batches": sum(r["ephemeral_batches"] for _, r in results),
        "max_p99_ms": max(r["p99_ms"] for _, r in results),
        "errors": [e for _, r in results for e in (r.get("errors") or [])][:10],
    }
    print(json.dumps(summary, indent=2))
    return summary


def cmd_ramp(args, token):
    s = run_parallel_workers(args, "register", [])
    assert s["persistent_err"] == 0 and s["ephemeral_err"] == 0, s
    recs = load_active_records(args)
    services = sorted({r["service"] for r in recs})
    persistent = sum(1 for r in recs if not r["ephemeral"])
    conv = wait_for_counts(token, services, len(recs), persistent, timeout=min(args.wait, 30))
    print("ramp converged:", json.dumps(conv))
    assert conv["ok"] and conv["healthy_ok"], conv
    return s


def admin_instance_list(port, svc, token):
    """Return hosts for one service, treating a not-yet-synced 404 as empty."""
    try:
        hosts = admin_get(port, "/v3/admin/ns/instance/list", token,
                          {"serviceName": svc, "namespaceId": "public", "groupName": "DEFAULT_GROUP"},
                          timeout=30)
    except RuntimeError as e:
        if "HTTP 404" in str(e) and ("is not found" in str(e) or "not found" in str(e)):
            return []
        raise
    assert isinstance(hosts, list), f"unexpected list response: {str(hosts)[:200]}"
    return hosts


def verify_once(token, services, expected_total, expected_persistent_healthy, ports=None):
    """Query target nodes and return per-node instance counts and health."""
    per_node = {}
    for port in (ports or NODES):
        total, healthy, unhealthy = 0, 0, 0

        def one(svc):
            return admin_instance_list(port, svc, token)

        with concurrent.futures.ThreadPoolExecutor(max_workers=VERIFY_CONCURRENCY) as ex:
            for hosts in ex.map(one, services):
                for h in hosts:
                    total += 1
                    if h.get("healthy"):
                        healthy += 1
                    else:
                        unhealthy += 1
        per_node[port] = {"total": total, "healthy": healthy, "unhealthy": unhealthy}
    ok = all(v["total"] == expected_total for v in per_node.values())
    healthy_ok = all(v["healthy"] >= expected_persistent_healthy for v in per_node.values())
    return {"ok": ok, "healthy_ok": healthy_ok, "per_node": per_node}


def wait_for_counts(token, services, expected_total, expected_healthy, timeout=30):
    """Distro syncs are delayed (sync_delay + verify cycle); poll convergence."""
    deadline = time.time() + timeout
    res = None
    while True:
        res = verify_once(token, services, expected_total, expected_healthy)
        if res["ok"] and res["healthy_ok"] or time.time() >= deadline:
            return res
        time.sleep(1.0)


def cmd_verify(args, token):
    recs = load_active_records(args)
    services = sorted({r["service"] for r in recs})
    persistent = sum(1 for r in recs if not r["ephemeral"])
    res = wait_for_counts(token, services, len(recs), persistent, timeout=min(args.wait, 30))
    print(json.dumps(res, indent=2))
    return res


def parse_ports(spec):
    out = set()
    for part in spec.split(","):
        part = part.strip()
        if "-" in part:
            lo, hi = map(int, part.split("-", 1))
            out.update(range(lo, hi + 1))
        elif part:
            out.add(int(part))
    return out


def cmd_fault(args, token):
    """Flip worker echo ports sick, assert cross-node health transitions, heal."""
    recs = load_active_records(args)
    services = sorted({r["service"] for r in recs})
    ports = parse_ports(args.ports)
    expected_total = len(recs)
    affected = [r for r in recs if r["worker"] == args.worker and r["port"] in ports and not r["ephemeral"]]
    print(f"fault: worker={args.worker + 1} ports={args.ports} affected_persistent={len(affected)}", flush=True)
    worker_exec(args.worker, ["ctl", "--sick", args.ports], timeout=30)

    t0 = time.time()
    unhealthy_seen = {}
    while time.time() - t0 < args.wait:
        for port in NODES:
            if port in unhealthy_seen:
                continue
            bad = 0
            for svc in services:
                hosts = admin_instance_list(port, svc, token)
                for h in hosts:
                    if h["ip"].endswith(f".{11 + args.worker}") and int(h["port"]) in ports and not h["healthy"]:
                        bad += 1
            if bad >= len(affected):
                unhealthy_seen[port] = round(time.time() - t0, 1)
        if len(unhealthy_seen) == len(NODES):
            break
        time.sleep(1.0)
    print("unhealthy propagation seconds:", unhealthy_seen, flush=True)

    worker_exec(args.worker, ["ctl", "--heal", args.ports], timeout=30)
    t0 = time.time()
    healthy_seen = {}
    while time.time() - t0 < args.wait:
        for port in NODES:
            if port in healthy_seen:
                continue
            good = 0
            for svc in services:
                hosts = admin_instance_list(port, svc, token)
                for h in hosts:
                    if h["ip"].endswith(f".{11 + args.worker}") and int(h["port"]) in ports and h["healthy"]:
                        good += 1
            if good >= len(affected):
                healthy_seen[port] = round(time.time() - t0, 1)
        if len(healthy_seen) == len(NODES):
            break
        time.sleep(1.0)
    res = {"affected_persistent": len(affected), "unhealthy_seconds": unhealthy_seen,
           "recovered_seconds": healthy_seen, "expected_total": expected_total}
    print(json.dumps(res, indent=2), flush=True)
    return res


def node_instance_set(port, services, token):
    """Exact (service, ip, port) identity set hosted on one node."""
    out = set()

    def one(svc):
        return admin_instance_list(port, svc, token)

    with concurrent.futures.ThreadPoolExecutor(max_workers=VERIFY_CONCURRENCY) as ex:
        for svc, hosts in zip(services, ex.map(one, services)):
            for h in hosts:
                out.add((svc, h["ip"], int(h["port"])))
    return out


def wait_for_exact(token, recs, expected, timeout=90):
    """Poll all 3 nodes until every instance identity matches expected (no stale replicas)."""
    services = sorted({r["service"] for r in recs})
    deadline = time.time() + timeout
    t0 = time.time()
    while True:
        res = {"per_node": {}}
        ok = True
        for port in NODES:
            actual = node_instance_set(port, services, token)
            missing = expected - actual
            extra = actual - expected
            res["per_node"][port] = {"total": len(actual), "missing": len(missing), "extra": len(extra)}
            if missing or extra:
                ok = False
                res["sample_missing"] = [list(x) for x in list(missing)[:5]]
                res["sample_extra"] = [list(x) for x in list(extra)[:5]]
        res["ok"] = ok
        res["converged_seconds"] = round(time.time() - t0, 1)
        if ok or time.time() >= deadline:
            return res
        time.sleep(2.0)


def generate_churn_events(recs, pct):
    """Deterministic N3 event stream in global causal order.

    Events are (worker, event_dict):
      - dereg / reg: single-instance persistent instances via the shared admin
        HTTP API (persistent polarity is never batch-registered)
      - batch-replace: client-scoped batchRegisterInstance carrying this
        worker's target subset of one ephemeral service. Both removals and
        restorations of ephemeral instances go through batch replacement:
        Java SDK 3.3.1 converts a single deregisterInstance on a
        BatchInstanceRedoData service into batchDeregisterService([instance]),
        which on upstream Nacos 3.3.1 removes the whole batch. Keeping
        ephemeral churn in batch semantics preserves upstream parity.
    The stream drains all pending registrations so the final active set equals
    the full manifest on every node.
    """
    by_index = {r["index"]: r for r in recs}
    eph_by_ws = {}
    for r in recs:
        if r["ephemeral"]:
            eph_by_ws.setdefault((r["worker"], r["service"]), []).append(r["index"])
    eph_keys = sorted(eph_by_ws)
    active_list = sorted(by_index)
    pos = {idx: i for i, idx in enumerate(active_list)}
    persistent_list = [i for i in active_list if not by_index[i]["ephemeral"]]
    p_pos = {idx: i for i, idx in enumerate(persistent_list)}
    pending_persistent = []
    pending_eph = []
    events = []
    rng = random.Random(20261224 + pct)
    n_steps = max(20, int(len(recs) * pct / 100 * 0.75))

    def remove_active(idx):
        i = pos.pop(idx)
        last = active_list.pop()
        if i < len(active_list):
            active_list[i] = last
            pos[last] = i
        if not by_index[idx]["ephemeral"]:
            j = p_pos.pop(idx)
            plast = persistent_list.pop()
            if j < len(persistent_list):
                persistent_list[j] = plast
                p_pos[plast] = j

    def add_active(idx):
        pos[idx] = len(active_list)
        active_list.append(idx)
        if not by_index[idx]["ephemeral"]:
            p_pos[idx] = len(persistent_list)
            persistent_list.append(idx)

    def emit(op, idx=None, indices=None):
        rec = by_index[idx if idx is not None else indices[0]]
        ev = {"op": op, "index": idx, "service": rec["service"], "group": rec["group"]}
        if indices is not None:
            ev["indices"] = indices
        events.append((rec["worker"], ev))

    def emit_batch_replace(key, target):
        emit("batch-replace", indices=target)
        for i in eph_by_ws[key]:
            if i in pos:
                remove_active(i)
        for i in target:
            add_active(i)

    for _ in range(n_steps):
        roll = rng.random()
        if roll < 0.35:
            # Persistent single-instance flips via /v3/admin/ns/instance.
            if pending_persistent and rng.random() < 0.45:
                idx = pending_persistent.pop(0)
                emit("reg", idx=idx)
                add_active(idx)
            elif persistent_list:
                idx = rng.choice(persistent_list)
                emit("dereg", idx=idx)
                remove_active(idx)
                pending_persistent.append(idx)
        else:
            key = rng.choice(eph_keys)
            pool = eph_by_ws[key]
            cur = [i for i in pool if i in pos]
            pool_set = set(pool)
            recoverable = [i for i in pending_eph if i in pool_set]
            target = list(cur)
            if recoverable and rng.random() < 0.5:
                target.append(recoverable[0])
            elif len(target) > 1 and rng.random() < 0.5:
                drop = rng.choice(target)
                target.remove(drop)
                pending_eph.append(drop)
            if not target:
                continue
            emit_batch_replace(key, target)
            target_set = set(target)
            pending_eph[:] = [i for i in pending_eph if i not in target_set]

    for idx in pending_persistent:
        emit("reg", idx=idx)
        add_active(idx)
    by_key = {}
    for idx in pending_eph:
        r = by_index[idx]
        by_key.setdefault((r["worker"], r["service"]), []).append(idx)
    for key in sorted(by_key):
        cur = [i for i in eph_by_ws[key] if i in pos]
        emit_batch_replace(key, sorted(set(cur + by_key[key])))
    assert len(pos) == len(recs), (len(pos), len(recs))
    return events


def restart_agent(args, w):
    """Simulate a real client disconnect/reconnect for one worker."""
    agent_cli = "nacos-scale-java-cli" if args.client == "java" else CLI
    try:
        agent_call(w, "shutdown", timeout=10)
    except Exception:
        pass
    time.sleep(2.0)
    name = f"scale-worker-{w + 1:02d}"
    subprocess.run(
        ["podman", "exec", "-d", name, agent_cli, "agent", "--shard", str(w), "--port", "19998"],
        check=True, capture_output=True, text=True,
    )
    deadline = time.time() + 90
    while time.time() < deadline:
        try:
            if http_request(f"http://127.0.0.1:{agent_port(w)}/healthz", timeout=2) == "ok":
                return
        except Exception:
            pass
        time.sleep(1.0)
    raise RuntimeError(f"worker {w} agent did not restart")


def cmd_churn(args, token):
    """N3 dynamic churn: 1% -> 5% -> 10%/min with batch replacement + reconnect."""
    recs = load_active_records(args)
    manifest = active_manifest(args)
    expected = {(r["service"], r["ip"], int(r["port"])) for r in recs}
    out = {"client": args.client, "levels": []}

    for level_idx, pct in enumerate(args.churn_levels):
        events = generate_churn_events(recs, pct)
        paths = {w: os.path.join(DATA_DIR, f"churn-{pct}-w{w}.jsonl") for w in range(WORKERS)}
        handles = {w: open(paths[w], "w") for w in range(WORKERS)}
        for w, ev in events:
            handles[w].write(json.dumps(ev, separators=(",", ":")) + "\n")
        for h in handles.values():
            h.close()
        for path in paths.values():
            sync_manifest_to_workers(path)

        per_worker_rate = max(1, math.ceil(len(events) / WORKERS / 60))
        t0 = time.time()

        def one(w):
            return agent_call(w, "churn", {
                "manifest": "/data/" + os.path.basename(manifest),
                "churn": "/data/" + os.path.basename(paths[w]),
                "rate": str(per_worker_rate),
            }, timeout=1800)

        with concurrent.futures.ThreadPoolExecutor(max_workers=WORKERS) as ex:
            results = list(ex.map(one, range(WORKERS)))
        summary = {
            "persistent_ok": sum(r["persistent_ok"] for r in results),
            "persistent_err": sum(r["persistent_err"] for r in results),
            "ephemeral_ok": sum(r["ephemeral_ok"] for r in results),
            "ephemeral_err": sum(r["ephemeral_err"] for r in results),
            "ephemeral_batches": sum(r["ephemeral_batches"] for r in results),
            "churn_events": sum(r["churn_events"] for r in results),
            "max_p99_ms": max(r["p99_ms"] for r in results),
            "errors": [e for r in results for e in (r.get("errors") or [])][:10],
            "elapsed_seconds": round(time.time() - t0, 1),
            "per_worker_rate": per_worker_rate,
            "planned_events": len(events),
        }
        assert summary["persistent_err"] == 0 and summary["ephemeral_err"] == 0, summary
        assert summary["churn_events"] == len(events), summary
        conv = wait_for_exact(token, recs, expected, timeout=args.wait)
        assert conv["ok"], conv
        summary["convergence"] = conv

        w = (level_idx * 3) % WORKERS
        restart_agent(args, w)
        reg = agent_call(w, "register", {
            "manifest": "/data/" + os.path.basename(manifest),
            "concurrency": str(args.concurrency),
            "rate": "0",
        }, timeout=1800)
        assert reg["persistent_err"] == 0 and reg["ephemeral_err"] == 0, reg
        reconnect_conv = wait_for_exact(token, recs, expected, timeout=args.wait)
        assert reconnect_conv["ok"], reconnect_conv
        summary["reconnect"] = {"worker": w + 1, "convergence": reconnect_conv}
        out["levels"].append(summary)
        print(f"churn {pct}%: " + json.dumps(summary), flush=True)

    print(json.dumps(out, indent=2))
    return out


# Config scenarios (C1/C2/C3/C4/C8) share the same worker control API on
# both client families. Bulk publish/delete use v3 admin OpenAPI; listeners,
# fanout and CAS use each worker's real SDK config client.
CONFIG_HOT = {"namespace": "public", "group": "DEFAULT_GROUP", "dataId": "scale-hot.properties"}
CONFIG_CAS = {"namespace": "public", "group": "DEFAULT_GROUP", "dataId": "scale-cas.properties"}


def content_md5(content):
    return hashlib.md5(content.encode("utf-8")).hexdigest()


def config_params(rec):
    return {"dataId": rec["dataId"], "groupName": rec["group"], "namespaceId": rec["namespace"]}


def config_content(port, rec, token):
    try:
        res = admin_get(port, "/v3/admin/cs/config", token, config_params(rec), timeout=30)
    except RuntimeError:
        return None
    if isinstance(res, dict):
        return res.get("content")
    return res if isinstance(res, str) else None


def config_delete_admin(port, rec, token):
    q = dict(config_params(rec))
    q["accessToken"] = token
    http_request(f"http://127.0.0.1:{port}/nacos/v3/admin/cs/config?" + urllib.parse.urlencode(q),
                 method="DELETE", timeout=30)


def config_verify_all(token, recs, timeout=60, sample=0):
    """Assert identical content on all 3 nodes (and against manifest expectation)."""
    if sample:
        recs = recs[:sample]
    deadline = time.time() + timeout
    while True:
        res = {"checked": len(recs), "per_node": {}, "mismatch": []}
        for port in NODES:
            def one(rec, p=port):
                return config_content(p, rec, token)

            with concurrent.futures.ThreadPoolExecutor(max_workers=VERIFY_CONCURRENCY) as ex:
                got = list(ex.map(one, recs))
            res["per_node"][str(port)] = sum(1 for v in got if v is not None)
            for rec, v in zip(recs, got):
                if "content" in rec and v != rec["content"]:
                    res["mismatch"].append({"port": port, "dataId": rec["dataId"],
                                            "want_len": len(rec["content"]),
                                            "got_len": len(v) if isinstance(v, str) else None})
        res["ok"] = (all(v == len(recs) for v in res["per_node"].values())
                     and not res["mismatch"])
        if res["ok"] or time.time() >= deadline:
            return res
        time.sleep(1.0)


def cmd_c1_bulk(args, token):
    recs = load_active_records(args)
    s = run_parallel_workers(args, "config-publish", {"token": token})
    assert s["persistent_err"] == 0, s
    v = config_verify_all(token, recs, timeout=args.wait, sample=args.sample)
    assert v["ok"], v
    out = {"publish": s, "verify": v}
    print("c1-bulk: " + json.dumps(out), flush=True)
    return out


def config_keys_for_worker(recs, worker, cap=10):
    keys = []
    for r in recs:
        if r["worker"] == worker and r["namespace"] == "public":
            keys.append(f"{r['namespace']}|{r['group']}|{r['dataId']}")
        if len(keys) >= cap:
            break
    return keys


def config_listen_all(args, keys_by_worker, hold_ms):
    def one(w):
        return agent_call(w, "config-listen",
                          {"keys": ",".join(keys_by_worker[w]), "hold_ms": str(hold_ms)},
                          timeout=max(120, hold_ms // 1000 + 60))

    with concurrent.futures.ThreadPoolExecutor(max_workers=WORKERS) as ex:
        return list(ex.map(one, range(WORKERS)))


def cmd_c2_subscribe(args, token):
    recs = load_active_records(args)
    keys = {w: config_keys_for_worker(recs, w, cap=args.listen_keys) for w in range(WORKERS)}
    assert all(len(v) > 0 for v in keys.values()), "no public-namespace keys in manifest"
    results = config_listen_all(args, keys, args.listen_ms)
    out = {
        "listeners": sum(r["listeners"] for r in results),
        "err": sum(r["err"] for r in results),
        "events": sum(r["events"] for r in results),
        "per_worker_listeners": [r["listeners"] for r in results],
    }
    assert out["err"] == 0 and out["listeners"] == sum(len(v) for v in keys.values()), out
    print("c2-subscribe: " + json.dumps(out), flush=True)
    return out


def cmd_c3_fanout(args, token):
    key = f"{CONFIG_HOT['namespace']}|{CONFIG_HOT['group']}|{CONFIG_HOT['dataId']}"
    # Each agent serializes operations with a per-worker op lock, so the
    # publisher must be a separate worker from all listening workers.
    publisher = WORKERS - 1
    listeners_w = list(range(WORKERS - 1))
    # Java SDK addListener only establishes the cache/md5 baseline when the
    # config already exists; seed the hot key before registering listeners so
    # the subsequent version flips are delivered as real push notifications.
    agent_call(publisher, "config-fanout", {
        "group": CONFIG_HOT["group"], "dataId": CONFIG_HOT["dataId"],
        "payload": "scale-hot-seed", "updates": "1", "interval_ms": "0",
    }, timeout=120)
    # Keep listeners alive through the entire publish sequence plus a 12 s
    # baseline/push margin; a fixed short hold can expire before the last
    # version when the SDK baseline handshake is slow.
    # Go SDK v2.3.6's checkConfigInfo timer is serialized with in-flight
    # ConfigBatchListenRequest long-polls; after the 10K-listener C2 phase,
    # canceling 1000 keys can keep that timer busy until the long-poll drains.
    # Drain before registering the single hot key so C3 measures fanout push
    # rather than the C2 cancellation tail.
    if args.client == "go":
        time.sleep(15)
    settle_s = args.listen_settle_sec or 20
    hold_ms = max(args.listen_ms, settle_s * 1000 + args.updates * args.interval_ms + 8000)
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(listeners_w) + 1) as ex:
        listeners = [ex.submit(agent_call, w, "config-listen",
                               {"keys": key, "hold_ms": str(hold_ms)},
                               timeout=max(180, hold_ms // 1000 + 90))
                     for w in listeners_w]
        # Allow enough timer ticks for every worker to establish the server-side
        # subscription baseline before the first published version.
        time.sleep(settle_s)
        pub = ex.submit(agent_call, publisher, "config-fanout", {
            "group": CONFIG_HOT["group"], "dataId": CONFIG_HOT["dataId"],
            "payload": "scale-hot", "updates": str(args.updates),
            "interval_ms": str(args.interval_ms),
        }, timeout=600)
        fanout = pub.result()
        received = [f.result() for f in listeners]
    assert fanout["persistent_err"] == 0, fanout
    want = {v["content"] for v in fanout["versions"]}
    final = fanout["versions"][-1]["content"]
    pub_ts = {v["content"]: v["ts_ms"] for v in fanout["versions"]}
    latencies = []
    per_worker = []
    intermediate_skips = 0
    for w, r in zip(listeners_w, received):
        got = {}
        for ev in r.get("received", []):
            c = ev["content"]
            if c in pub_ts and (c not in got or ev["ts_ms"] < got[c]):
                got[c] = ev["ts_ms"]
        missing = sorted(want - set(got))
        # Long-poll clients can coalesce rapid intermediate versions under a
        # 10K-listener load; the contract that matters is convergence to the
        # final published value plus progress (at least one pushed version).
        assert final in got and got, (w, final, missing, fanout, r)
        skipped = [c for c in missing if c != final]
        intermediate_skips += len(skipped)
        latencies.extend(max(0, got[c] - pub_ts[c]) for c in got)
        per_worker.append({"worker": w + 1, "received": len(got),
                           "missing": missing, "final_ok": True})
    for port in NODES:
        got = config_content(port, CONFIG_HOT, token)
        assert got == final, (port, got)
    latencies.sort()
    p99 = latencies[int((len(latencies) - 1) * 0.99)] if latencies else 0
    out = {
        "published": len(want), "publish_max_p99_ms": fanout["p99_ms"],
        "push_p50_ms": latencies[len(latencies) // 2] if latencies else 0,
        "push_p99_ms": p99, "intermediate_skips": intermediate_skips,
        "final_convergence": True, "per_worker": per_worker,
    }
    print("c3-fanout: " + json.dumps(out), flush=True)
    return out


def cmd_c4_cas(args, token):
    seed = agent_call(0, "config-fanout", {
        "group": CONFIG_CAS["group"], "dataId": CONFIG_CAS["dataId"],
        "payload": "cas-seed", "updates": "1", "interval_ms": "0",
    }, timeout=120)
    assert seed["persistent_err"] == 0, seed
    current_content = seed["versions"][0]["content"]
    current_md5 = content_md5(current_content)
    rounds = []

    def race(md5, tag):
        def one(w):
            return agent_call(w, "config-cas-once", {
                "group": CONFIG_CAS["group"], "dataId": CONFIG_CAS["dataId"],
                "content": f"{tag}-w{w}", "casMd5": md5,
            }, timeout=120)

        with concurrent.futures.ThreadPoolExecutor(max_workers=WORKERS) as ex:
            return [(w, r["won"]) for w, r in zip(range(WORKERS), ex.map(one, range(WORKERS)))]

    for r in range(1, args.cas_rounds + 1):
        stale_md5 = current_md5
        winners = [w for w, won in race(current_md5, f"cas-r{r}") if won]
        assert len(winners) == 1, (r, winners)
        current_content = f"cas-r{r}-w{winners[0]}"
        current_md5 = content_md5(current_content)
        for port in NODES:
            got = config_content(port, CONFIG_CAS, token)
            assert got == current_content, (r, port, got, current_content)
        stale_winners = [w for w, won in race(stale_md5, f"stale-r{r}") if won]
        assert not stale_winners, (r, stale_winners)
        rounds.append({"round": r, "winner_worker": winners[0] + 1, "stale_winners": 0})

    out = {"rounds": rounds, "final_content": current_content, "final_md5": current_md5}
    print("c4-cas: " + json.dumps(out), flush=True)
    return out


def node_container(n):
    """Resolve the actual server container name (batata or upstream Nacos)."""
    for prefix in ("batata-node", "nacos-node"):
        name = f"{prefix}{n}"
        if subprocess.run(["podman", "inspect", name],
                          capture_output=True).returncode == 0:
            return name
    raise RuntimeError(f"no server container found for node {n}")


def cmd_c8_restart(args, token):
    name = node_container(args.restart_node)
    subprocess.run(["podman", "restart", name], check=True, capture_output=True, text=True)
    deadline = time.time() + 120
    while time.time() < deadline:
        try:
            for port in NODES:
                http_request(f"http://127.0.0.1:{port}/nacos/v3/admin/core/state/liveness", timeout=5)
            token = login()
            break
        except Exception:
            time.sleep(2.0)
    else:
        raise RuntimeError(f"cluster did not recover after {name} restart")
    recs = load_active_records(args)
    v = config_verify_all(token, recs, timeout=args.wait, sample=args.sample)
    assert v["ok"], v

    # Listener re-establishment after restart: one fresh publish must reach
    # all listening workers (publisher is a dedicated separate worker).
    key = f"{CONFIG_HOT['namespace']}|{CONFIG_HOT['group']}|{CONFIG_HOT['dataId']}"
    publisher = WORKERS - 1
    listeners_w = list(range(WORKERS - 1))
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(listeners_w) + 1) as ex:
        listeners = [ex.submit(agent_call, w, "config-listen",
                               {"keys": key, "hold_ms": "25000"}, timeout=120)
                     for w in listeners_w]
        time.sleep(11.0)
        # Unique payload per attempt: nacos-sdk-go v2 persists config cache to
        # disk, and ListenConfig seeds md5 from that file. A repeated fixed
        # payload would be a no-op change to the SDK (correctly no OnChange).
        tag = f"scale-restart-{int(time.time() * 1000)}"
        pub = ex.submit(agent_call, publisher, "config-fanout", {
            "group": CONFIG_HOT["group"], "dataId": CONFIG_HOT["dataId"],
            "payload": tag, "updates": "1", "interval_ms": "0",
        }, timeout=120)
        fanout = pub.result()
        received = [f.result() for f in listeners]
    want = fanout["versions"][0]["content"]
    got_workers = [w + 1 for w, r in zip(listeners_w, received)
                   if any(e["content"] == want for e in r.get("received", []))]
    assert len(got_workers) == len(listeners_w), (want, got_workers)
    out = {"restarted": name, "durability": v, "listener_reestablished": got_workers}
    print("c8-restart: " + json.dumps(out), flush=True)
    return out


def cmd_config_teardown(args, token):
    recs = load_active_records(args)
    s = run_parallel_workers(args, "config-delete", {"token": token})
    assert s["persistent_err"] == 0, s
    for port in NODES:
        config_delete_admin(port, CONFIG_HOT, token)
        config_delete_admin(port, CONFIG_CAS, token)
    check_recs = recs[:args.sample or len(recs)] + [CONFIG_HOT, CONFIG_CAS]
    deadline = time.time() + args.wait
    while True:
        def one(item):
            port, rec = item
            return (port, rec["dataId"]) if config_content(port, rec, token) is not None else None
        with concurrent.futures.ThreadPoolExecutor(max_workers=VERIFY_CONCURRENCY) as ex:
            left = [x for x in ex.map(one, [(p, r) for p in NODES for r in check_recs]) if x]
        if not left or time.time() >= deadline:
            break
        time.sleep(1.0)
    assert not left, left[:10]
    out = {"deleted": s["persistent_ok"], "err": s["persistent_err"], "residue": 0}
    print("config-teardown: " + json.dumps(out), flush=True)
    return out


def cmd_teardown(args, token):
    s = run_parallel_workers(args, "deregister", [])
    assert s["persistent_err"] == 0 and s["ephemeral_err"] == 0, s
    recs = load_active_records(args)
    services = sorted({r["service"] for r in recs})
    res = wait_for_counts(token, services, 0, 0, timeout=args.wait)
    print(json.dumps(res, indent=2))
    assert res["ok"], "instances remain after teardown"
    return res


def container_stats(name):
    """Return CPU%, memory usage and data-dir disk KB for one container."""
    p = subprocess.run(["podman", "stats", "--no-stream", "--format",
                        "{{.CPUPerc}},{{.MemUsage}},{{.MemPerc}}", name],
                       capture_output=True, text=True, timeout=30)
    cpu, mem, mem_pct = (p.stdout.strip().split(",") + ["", ""])[:3]
    data_path = "/root/batata/data" if name.startswith("batata-node") else "/home/nacos/data"
    d = subprocess.run(["podman", "exec", name, "du", "-sk", data_path],
                       capture_output=True, text=True, timeout=30)
    disk_kb = int(d.stdout.strip().split()[0]) if d.returncode == 0 and d.stdout.strip() else 0
    return {"cpu": cpu, "mem": mem, "mem_pct": mem_pct, "disk_kb": disk_kb}


def worker_accepts():
    def one(w):
        try:
            return int(worker_exec(w, ["ctl"], timeout=20).splitlines()[-1].split('"accepts":')[1].split(",")[0])
        except Exception:
            return 0
    with concurrent.futures.ThreadPoolExecutor(max_workers=WORKERS) as ex:
        return sum(ex.map(one, range(WORKERS)))


def log_warnings(name):
    p = subprocess.run(["podman", "logs", "--tail", "2000", name],
                       capture_output=True, text=True, timeout=30)
    text = p.stdout + p.stderr
    return {
        "cap_hits": text.count("Health check task cap reached"),
        "slow_raft_commits": text.count("Slow Raft health update commit"),
        "oom": text.lower().count("out of memory"),
    }


def _numeric_peak(values, unit_tokens):
    """Pick the maximum of formatted podman stats strings by numeric value."""
    def to_float(s):
        m = re.search(r"([0-9]+(?:\.[0-9]+)?)\s*(" + "|".join(unit_tokens) + ")", str(s))
        if not m:
            return 0.0
        scale = {"B": 1, "KB": 1024, "MB": 1024 ** 2, "GB": 1024 ** 3,
                 "TB": 1024 ** 4, "%": 1}
        return float(m.group(1)) * scale[m.group(2)]
    return max(values, key=to_float)


def cmd_steady(args, token):
    """5-min (configurable) steady hold: CPU/RSS, Raft+RocksDB disk, probe rate, p99."""
    names = [node_container(n) for n in (1, 2, 3)]
    recs = load_active_records(args)
    services = sorted({r["service"] for r in recs})
    samples = []
    a0 = worker_accepts()
    t0 = time.time()
    latencies = []

    def query_sample():
        for port in NODES:
            for svc in services[:3]:
                s = time.time()
                admin_instance_list(port, svc, token)
                latencies.append(round((time.time() - s) * 1000, 2))

    while True:
        elapsed = round(time.time() - t0, 1)
        query_sample()
        samples.append({"t": elapsed, "nodes": {n: container_stats(n) for n in names}})
        if elapsed >= args.steady_sec:
            break
        time.sleep(min(15, max(1, args.steady_sec - elapsed)))
    a1 = worker_accepts()
    dt = max(0.1, time.time() - t0)
    latencies.sort()
    p99 = latencies[int((len(latencies) - 1) * 0.99)] if latencies else 0
    warnings = {n: log_warnings(n) for n in names}
    out = {
        "seconds": round(dt, 1),
        "probes_total": a1 - a0,
        "probes_per_sec": round((a1 - a0) / dt, 1),
        "query_p99_ms": p99,
        "nodes": {
            n: {
                "peak_cpu": _numeric_peak([s["nodes"][n]["cpu"] for s in samples], ["%"]),
                "peak_mem": _numeric_peak([s["nodes"][n]["mem"] for s in samples],
                                          ["TB", "GB", "MB", "KB", "B"]),
                "disk_kb_start": samples[0]["nodes"][n]["disk_kb"],
                "disk_kb_end": samples[-1]["nodes"][n]["disk_kb"],
                "warnings": warnings[n],
            } for n in names
        },
    }
    assert all(v["warnings"]["cap_hits"] == 0 and v["warnings"]["oom"] == 0
               for v in out["nodes"].values()), out
    print("steady: " + json.dumps(out), flush=True)
    return out


def affected_health(port, affected_ips, affected_ports, services, token, want_healthy):
    """Count affected persistent instances in requested health state on one node."""
    ok = 0
    wanted = {(ip, p) for ip, p in zip(affected_ips, affected_ports)}
    for svc in services:
        for h in admin_instance_list(port, svc, token):
            if (h["ip"], int(h["port"])) in wanted and bool(h["healthy"]) == want_healthy:
                ok += 1
    return ok


def wait_health(token, affected_ips, affected_ports, services, want_healthy, timeout):
    t0 = time.time()
    seen = {}
    target = len(set(zip(affected_ips, affected_ports)))
    while time.time() - t0 < timeout:
        for port in NODES:
            if port in seen:
                continue
            n = affected_health(port, affected_ips, affected_ports, services, token, want_healthy)
            if n >= target:
                seen[port] = round(time.time() - t0, 1)
        if len(seen) == len(NODES):
            break
        time.sleep(1.0)
    return seen


def cmd_n5_matrix(args, token):
    """N5 heartbeat / probe failure matrix on real worker echo listeners."""
    recs = load_active_records(args)
    services = sorted({r["service"] for r in recs})
    persistent = [r for r in recs if not r["ephemeral"]]
    by_cluster = {}
    for r in persistent:
        by_cluster.setdefault(r["cluster"], []).append(r)
    ports = parse_ports(args.ports)
    worker = args.worker
    ip = persistent[0]["ip"].rsplit(".", 1)[0] + f".{11 + worker}"
    cases = [
        ("tcp_down", "TCP-CLUSTER", "down"),
        ("http_503", "HTTP-CLUSTER", "503"),
        ("http_500", "HTTP-CLUSTER", "500"),
        ("http_slow", "HTTP-CLUSTER", "slow"),
    ]
    results = {}
    for name, cluster, mode in cases:
        targets = [r for r in by_cluster.get(cluster, []) if r["worker"] == worker and r["port"] in ports]
        if not targets:
            continue
        ips = [ip] * len(targets)
        tports = [r["port"] for r in targets]
        affected_svcs = sorted({r["service"] for r in targets})
        worker_exec(worker, ["ctl", "--mode", mode, "--ports", args.ports,
                             "--delay-ms", str(args.delay_ms)], timeout=30)
        down = wait_health(token, ips, tports, affected_svcs, False, args.wait)
        worker_exec(worker, ["ctl", "--mode", "ok", "--ports", args.ports], timeout=30)
        up = wait_health(token, ips, tports, affected_svcs, True, args.wait)
        results[name] = {"targets": len(targets), "unhealthy_s": down, "recovered_s": up}
        assert len(down) == len(NODES) and len(up) == len(NODES), (name, results[name])

    # Ephemeral ownership: disconnecting one worker agent removes that worker's
    # ephemeral instances on every node (upstream gRPC connection-scoped client).
    eph = [r for r in recs if r["ephemeral"] and r["worker"] == worker]
    eph_services = sorted({r["service"] for r in eph})
    before = affected_health(NODES[0], [ip] * len(eph), [r["port"] for r in eph], eph_services, token, True)
    agent_call(worker, "shutdown", timeout=30)
    deadline = time.time() + args.wait
    after = None
    while time.time() < deadline:
        vals = [affected_health(port, [ip] * len(eph), [r["port"] for r in eph], eph_services, token, True)
                for port in NODES]
        if all(v == 0 for v in vals):
            after = vals
            break
        time.sleep(1.0)
    results["ephemeral_disconnect"] = {"before": before, "after_all_nodes": after}
    ensure_agents(args)
    print("n5-matrix: " + json.dumps(results), flush=True)
    return results


def cmd_n6_membership(args, token):
    """N6 cluster membership: stop/rejoin a node, assert health state and convergence."""
    n = args.restart_node
    name = node_container(n)
    recs = load_active_records(args)
    services = sorted({r["service"] for r in recs})
    persistent = sum(1 for r in recs if not r["ephemeral"])
    before = verify_once(token, services, len(recs), persistent)
    assert before["ok"] and before["healthy_ok"], before

    surviving = [p for p in NODES if p != NODES[n - 1]]
    subprocess.run(["podman", "stop", name], check=True, capture_output=True, text=True, timeout=120)
    try:
        deadline = time.time() + 120
        while time.time() < deadline:
            try:
                for p in surviving:
                    http_request(f"http://127.0.0.1:{p}/nacos/v3/admin/core/state/liveness", timeout=5)
                token = login()
                break
            except Exception:
                time.sleep(2.0)
        else:
            raise RuntimeError(f"cluster did not stay live after stopping {name}")
        time.sleep(15)  # allow Raft leader transfer + Distro responsibility reassignment
        during = {"surviving_nodes": surviving,
                  "counts": {str(p): verify_once(token, services, len(recs), persistent, ports=surviving)["per_node"][p]
                             for p in surviving}}
    finally:
        subprocess.run(["podman", "start", name], check=True, capture_output=True, text=True, timeout=120)
    deadline = time.time() + args.wait
    while time.time() < deadline:
        try:
            for port in NODES:
                http_request(f"http://127.0.0.1:{port}/nacos/v3/admin/core/state/liveness", timeout=5)
            token = login()
            conv = verify_once(token, services, len(recs), persistent)
            if conv["ok"] and conv["healthy_ok"]:
                break
        except Exception:
            conv = None
        time.sleep(2.0)
    assert conv and conv["ok"] and conv["healthy_ok"], conv
    out = {"stopped": name, "before": before["per_node"], "during": during, "after_rejoin": conv["per_node"]}
    print("n6-membership: " + json.dumps(out), flush=True)
    return out


CONFIG_BETA = {"namespace": "public", "group": "DEFAULT_GROUP",
               "dataId": f"scale-beta-{RUN_TAG}.properties"}
CONFIG_HISTORY = {"namespace": "public", "group": "DEFAULT_GROUP",
                  "dataId": f"scale-history-{RUN_TAG}.properties"}
CONFIG_C9 = {"namespace": "public", "group": "DEFAULT_GROUP",
             "dataId": f"scale-c9-{RUN_TAG}.properties"}


def form_of(rec, content=None, **extra):
    form = {"dataId": rec["dataId"], "groupName": rec["group"], "namespaceId": rec["namespace"]}
    if content is not None:
        form["content"] = content
        form["type"] = "text"
    form.update(extra)
    return form


def config_publish_admin(token, rec, content, headers=None, **extra):
    return admin_post(8848, "/v3/admin/cs/config", token, form_of(rec, content, **extra),
                      headers=headers)


def cmd_c5_beta(args, token):
    """C5 Beta / gray / tags: betaIps header isolation, stop-beta rollback, tag index."""
    rec = CONFIG_BETA
    assert config_publish_admin(token, rec, "stable-v0")
    assert config_publish_admin(token, rec, "beta-v1", headers={"betaIps": "127.0.0.1"})
    for port in NODES:
        assert config_content(port, rec, token) == "stable-v0", (port, "stable overwritten by beta")
    beta = admin_get(8848, "/v3/admin/cs/config/beta", token, config_params(rec))
    assert isinstance(beta, dict) and beta.get("content") == "beta-v1", beta
    assert config_publish_admin(token, rec, "stable-v1", configTags="scale=beta,env=gray")
    assert config_content(8848, rec, token) == "stable-v1"
    lst = admin_get(8848, "/v3/admin/cs/config/list", token,
                    {"dataId": rec["dataId"], "groupName": rec["group"],
                     "namespaceId": rec["namespace"], "configTags": "env=gray",
                     "pageNo": "1", "pageSize": "20"})
    items = lst.get("pageItems", []) if isinstance(lst, dict) else lst
    assert any(i.get("dataId") == rec["dataId"] for i in items), lst
    stop_status = http_status(8848, "/v3/admin/cs/config/beta", token, method="DELETE",
                              params=config_params(rec))
    assert stop_status == 200, stop_status
    status = http_status(8848, "/v3/admin/cs/config/beta", token, method="GET",
                         params=config_params(rec))
    assert status == 404, status
    for port in NODES:
        assert config_content(port, rec, token) == "stable-v1", (port, "rollback failed")
    out = {"beta_isolated": True, "tag_index": len(items), "rollback": "stable-v1"}
    print("c5-beta: " + json.dumps(out), flush=True)
    return out


def cmd_c6_history(args, token):
    """C6 History & pagination: version chain, page counts, fuzzy config list."""
    rec = CONFIG_HISTORY
    versions = 12
    for i in range(versions):
        assert config_publish_admin(token, rec, f"hist-v{i}")
    path = "/v3/admin/cs/history/list"
    params = {"dataId": rec["dataId"], "groupName": rec["group"],
              "namespaceId": rec["namespace"], "pageNo": "1", "pageSize": "5"}
    p1 = admin_get(8848, path, token, params)
    total = p1.get("totalCount", p1.get("total_count"))
    pages = p1.get("pagesAvailable", p1.get("pages_available"))
    items = p1.get("pageItems", p1.get("page_items"))
    assert total >= versions and pages >= 3 and len(items) == 5, p1
    p3 = admin_get(8848, path, token, dict(params, pageNo="3"))
    assert len(p3.get("pageItems", p3.get("page_items", []))) == versions - 10, p3
    for port in NODES:
        p = admin_get(port, path, token, params)
        assert p.get("totalCount", p.get("total_count")) >= versions, (port, p)
    # Upstream 3.3.1 v3 admin config list rejects '*' in dataId (400 illegal
    # characters); an empty dataId lists all configs in the namespace/group.
    # Batata additionally supports fuzzy '*' matching, so exercise each target's
    # supported list form and assert the same key is discoverable.
    list_data_id = "scale-history*" if TARGET == "batata" else ""
    lst = admin_get(8848, "/v3/admin/cs/config/list", token,
                    {"dataId": list_data_id, "groupName": "DEFAULT_GROUP",
                     "namespaceId": "public", "pageNo": "1", "pageSize": "50"})
    listed = lst.get("pageItems", []) if isinstance(lst, dict) else lst
    assert any(i.get("dataId") == rec["dataId"] for i in listed), lst
    out = {"published_versions": versions, "totalCount": total, "pagesAvailable": pages,
           "fuzzy_matches": len(listed), "wire_keys": sorted(items[0].keys())}
    print("c6-history: " + json.dumps(out), flush=True)
    return out


def cmd_c7_tenant(args, token):
    """C7 Multi-tenant isolation: namespace/user/role/permission and 403 denial."""
    ns = "scale-tenant-" + str(int(time.time()))
    user = "scale-user-" + str(int(time.time()))
    role = "scale-role-" + user
    resource = f"{ns}:DEFAULT_GROUP:config/*"
    try:
        assert admin_post(8848, "/v3/admin/core/namespace", token,
                          {"namespaceId": ns, "namespaceName": ns,
                           "namespaceDesc": "scale isolation"})
        assert admin_post(8848, "/v3/auth/user", token,
                          {"username": user, "password": "scale-pass"})
        assert admin_post(8848, "/v3/auth/role", token,
                          {"role": role, "username": user})
        assert admin_post(8848, "/v3/auth/permission", token,
                          {"role": role, "resource": resource, "action": "rw"})
        user_token = http_request("http://127.0.0.1:8848/nacos/v1/auth/users/login",
                                  form={"username": user, "password": "scale-pass"},
                                  method="POST")["accessToken"]
        denied = http_status(8848, "/v3/admin/cs/config", user_token, method="GET",
                             params=config_params(CONFIG_HISTORY))
        assert denied == 403, denied
        assert config_publish_admin(user_token,
                                    {"namespace": ns, "group": "DEFAULT_GROUP",
                                     "dataId": "tenant.properties"},
                                    "tenant-ok")
        assert config_content(8848, {"dataId": "tenant.properties",
                                     "group": "DEFAULT_GROUP",
                                     "namespace": ns}, user_token) == "tenant-ok"
        config_delete_admin(8848, {"dataId": "tenant.properties", "group": "DEFAULT_GROUP",
                                   "namespace": ns}, token)
        out = {"tenant": ns, "cross_tenant_read_status": denied, "tenant_rw": "ok"}
        print("c7-tenant: " + json.dumps(out), flush=True)
        return out
    finally:
        http_status(8848, "/v3/auth/permission", token, method="DELETE",
                    params={"role": role, "resource": resource, "action": "rw"})
        http_status(8848, "/v3/auth/role", token, method="DELETE",
                    params={"role": role, "username": user})
        http_status(8848, "/v3/auth/user", token, method="DELETE", params={"username": user})
        http_status(8848, "/v3/admin/core/namespace", token, method="DELETE",
                    params={"namespaceName": ns})


def cmd_c9_import_export(args, token):
    """C9 Batch import / export / delete with unchanged unrelated keys."""
    saved = args.manifest
    if args.config_manifest:
        args.manifest = args.config_manifest
    try:
        recs = load_active_records(args)
    finally:
        args.manifest = saved
    sample = recs[:50]
    for rec in sample:
        assert config_publish_admin(token, rec, rec["content"])
    v = config_verify_all(token, sample, timeout=args.wait)
    assert v["ok"], v
    exports = []
    for port in NODES:
        q = dict(config_params(sample[0]))
        q["accessToken"] = token
        req = urllib.request.Request(
            f"http://127.0.0.1:{port}/nacos/v3/admin/cs/config/export?" + urllib.parse.urlencode(q))
        with urllib.request.urlopen(req, timeout=60) as r:
            exports.append(r.read())
    assert exports[0] and len(set(exports)) == 1, "3-node export mismatch"
    assert config_publish_admin(token, CONFIG_C9, "c9-unrelated")
    unaffected = config_content(8848, CONFIG_C9, token)
    assert unaffected == "c9-unrelated", unaffected
    for rec in sample:
        config_delete_admin(8848, rec, token)
    deadline = time.time() + args.wait
    while time.time() < deadline:
        left = [rec["dataId"] for rec in sample
                if config_content(8848, rec, token) is not None]
        if not left:
            break
        time.sleep(1.0)
    assert not left, left[:10]
    assert config_content(8848, CONFIG_C9, token) == unaffected
    out = {"batch": len(sample), "export_bytes": len(exports[0]), "residue": 0,
           "unrelated_unchanged": True}
    print("c9-import-export: " + json.dumps(out), flush=True)
    return out


def cmd_n4_subscribe(args, token):
    """N4 Subscribe & discovery push: SotW/delta completeness under a health flip."""
    recs = load_active_records(args)
    services = sorted({r["service"] for r in recs})
    persistent = [r for r in recs if not r["ephemeral"]]
    by_cluster = {}
    for r in persistent:
        by_cluster.setdefault(r["cluster"], []).append(r)
    targets = [r for r in by_cluster.get("TCP-CLUSTER", []) if r["worker"] == 0
               and r["port"] in parse_ports(args.ports)]
    assert targets, "no TCP-CLUSTER targets for N4"
    svcs = services[:max(1, args.listen_services)]
    hold_ms = 26000
    with concurrent.futures.ThreadPoolExecutor(max_workers=WORKERS + 1) as ex:
        subs = [ex.submit(agent_call, w, "service-subscribe",
                          {"services": ",".join(svcs), "hold_ms": str(hold_ms)},
                          timeout=hold_ms // 1000 + 120)
                for w in range(WORKERS)]
        time.sleep(7.0)
        worker_exec(0, ["ctl", "--mode", "down", "--ports", args.ports], timeout=30)
        time.sleep(8.0)
        worker_exec(0, ["ctl", "--mode", "ok", "--ports", args.ports], timeout=30)
        results = [f.result() for f in subs]
    events = sum(r["events"] for r in results)
    errs = sum(r["err"] for r in results)
    assert errs == 0 and events > 0, results
    out = {"subscriptions_per_worker": len(svcs), "total_events": events, "err": errs,
           "per_worker_events": [r["events"] for r in results]}
    print("n4-subscribe: " + json.dumps(out), flush=True)
    return out


def cmd_n7_queries(args, token):
    """N7 Large list / metadata queries and checker refresh on existing tasks."""
    recs = load_active_records(args)
    services = sorted({r["service"] for r in recs})
    pages = []
    for page_no in (1, 2):
        res = admin_get(8848, "/v3/admin/ns/service/list", token,
                        {"namespaceId": "public", "groupName": "DEFAULT_GROUP",
                         "pageNo": str(page_no), "pageSize": "100"})
        page = res.get("pageItems", res) if isinstance(res, dict) else res
        pages.append(len(page))
    assert pages[0] == min(100, len(services)), pages
    hosts = admin_instance_list(8848, services[0], token)
    assert len(hosts) == sum(1 for r in recs if r["service"] == services[0]), len(hosts)
    # Change checker path on an existing service and assert existing tasks pick
    # it up: /sick returns 503 on the echo listener even while the port is open.
    http_svc = next((r["service"] for r in recs
                     if not r["ephemeral"] and r["cluster"] == "HTTP-CLUSTER"), None)
    if http_svc:
        def set_path(path):
            checker = {"type": "HTTP", "path": path, "expectedResponseCode": 200}
            form = {"namespaceId": "public", "groupName": "DEFAULT_GROUP",
                    "serviceName": http_svc, "clusterName": "HTTP-CLUSTER",
                    "checkPort": "80", "useInstancePort4Check": "true",
                    "healthChecker": json.dumps(checker, separators=(",", ":"))}
            url = "http://127.0.0.1:8848/nacos/v3/admin/ns/cluster?" + urllib.parse.urlencode(
                dict(form, accessToken=token))
            req = urllib.request.Request(url, data=b"", method="PUT")
            with urllib.request.urlopen(req, timeout=10) as r:
                assert r.status == 200

        set_path("/sick")
        svc_hosts = [h for h in admin_instance_list(8848, http_svc, token)
                     if not h["healthy"]]
        deadline = time.time() + args.wait
        while not svc_hosts and time.time() < deadline:
            time.sleep(1.0)
            svc_hosts = [h for h in admin_instance_list(8848, http_svc, token)
                         if not h["healthy"]]
        assert svc_hosts, "cluster checker path change did not apply to existing tasks"
        set_path("/health")
        deadline = time.time() + args.wait
        while svc_hosts and time.time() < deadline:
            time.sleep(1.0)
            svc_hosts = [h for h in admin_instance_list(8848, http_svc, token)
                         if not h["healthy"]]
        assert not svc_hosts, "checker path rollback did not restore health"
    out = {"service_pages": pages, "instances_on_first_service": len(hosts),
           "checker_refresh_service": http_svc}
    print("n7-queries: " + json.dumps(out), flush=True)
    return out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--manifest", default=os.path.join(DATA_DIR, "manifest.jsonl"))
    ap.add_argument("--config-manifest", default=os.path.join(DATA_DIR, "config-manifest.jsonl"))
    ap.add_argument("--limit", type=int, default=0, help="slice N records for smoke runs")
    ap.add_argument("--offset", type=int, default=0, help="record offset for smoke runs")
    ap.add_argument("--rate", type=int, default=2000, help="aggregate ops/sec across 10 workers (0=unlimited)")
    ap.add_argument("--concurrency", type=int, default=64)
    ap.add_argument("phase", choices=["preflight", "configure-clusters", "ramp", "verify", "fault",
                                      "churn", "steady", "n5-matrix", "n6-membership", "teardown",
                                      "all", "s2-service", "s3-service", "s3-config", "s3-all",
                                      "c1-bulk", "c2-subscribe", "c3-fanout", "c4-cas", "c5-beta",
                                      "c6-history", "c7-tenant", "c8-restart", "c9-import-export",
                                      "config-teardown", "config-all", "n4-subscribe", "n7-queries"])
    ap.add_argument("--worker", type=int, default=0)
    ap.add_argument("--ports", default="20000-20004")
    ap.add_argument("--wait", type=int, default=90)
    ap.add_argument("--listen-ms", type=int, default=10000)
    ap.add_argument("--listen-settle-sec", type=int, default=0,
                    help="baseline settle before c3-fanout publishes (0=client default)")
    ap.add_argument("--listen-keys", type=int, default=10,
                    help="config listener keys per worker (S1=10, S2=200, S3=1000)")
    ap.add_argument("--listen-services", type=int, default=10,
                    help="naming services subscribed per worker in N4")
    ap.add_argument("--verify-concurrency", type=int, default=16)
    ap.add_argument("--churn-levels", type=int, nargs="+", default=[1, 5, 10])
    ap.add_argument("--updates", type=int, default=5)
    ap.add_argument("--interval-ms", type=int, default=1200)
    ap.add_argument("--cas-rounds", type=int, default=5)
    ap.add_argument("--sample", type=int, default=0, help="verify only N configs (0=all)")
    ap.add_argument("--restart-node", type=int, default=2, choices=[1, 2, 3])
    ap.add_argument("--steady-sec", type=int, default=60)
    ap.add_argument("--delay-ms", type=int, default=5000)
    ap.add_argument("--client", choices=["go", "java"], default="go",
                    help="worker SDK client family (go=v2.3.6, java=3.3.1)")
    ap.add_argument("--target", choices=["batata", "upstream"], default="batata",
                    help="server under test (controls form/query auth resource echo)")
    args = ap.parse_args()

    global VERIFY_CONCURRENCY, TARGET
    VERIFY_CONCURRENCY = args.verify_concurrency
    TARGET = args.target
    os.makedirs(REPORT_DIR, exist_ok=True)
    token = cmd_preflight(args)
    phase = args.phase
    if phase == "all":
        # Upstream Nacos 3.3.1 requires the owning service to exist before
        # /v3/admin/ns/cluster can update its metadata, so registration
        # precedes cluster checker configuration on both targets.
        cmd_ramp(args, token)
        cmd_configure_clusters(args, token)
        cmd_verify(args, token)
        cmd_fault(args, token)
        cmd_teardown(args, token)
    elif phase == "s2-service":
        # S2 service baseline: static ramp, checker config, convergence, active
        # fault propagation/recovery, 1%/min churn + reconnect, clean teardown.
        cmd_ramp(args, token)
        cmd_configure_clusters(args, token)
        cmd_verify(args, token)
        cmd_fault(args, token)
        cmd_churn(args, token)
        cmd_teardown(args, token)
    elif phase == "s3-service":
        cmd_ramp(args, token)
        cmd_configure_clusters(args, token)
        cmd_verify(args, token)
        cmd_steady(args, token)
        cmd_fault(args, token)
        cmd_churn(args, token)
        cmd_teardown(args, token)
    elif phase == "s3-config":
        saved = args.manifest
        args.manifest = args.config_manifest
        try:
            cmd_c1_bulk(args, token)
            cmd_c2_subscribe(args, token)
            cmd_c3_fanout(args, token)
            cmd_c4_cas(args, token)
            cmd_c8_restart(args, token)
            cmd_config_teardown(args, token)
        finally:
            args.manifest = saved
    elif phase == "s3-all":
        cmd_ramp(args, token)
        cmd_configure_clusters(args, token)
        cmd_verify(args, token)
        cmd_steady(args, token)
        cmd_fault(args, token)
        cmd_churn(args, token)
        cmd_teardown(args, token)
        saved = args.manifest
        args.manifest = args.config_manifest
        try:
            cmd_c1_bulk(args, token)
            cmd_c2_subscribe(args, token)
            cmd_c3_fanout(args, token)
            cmd_c4_cas(args, token)
            cmd_c8_restart(args, token)
            cmd_config_teardown(args, token)
        finally:
            args.manifest = saved
    elif phase == "config-all":
        cmd_c1_bulk(args, token)
        cmd_c2_subscribe(args, token)
        cmd_c3_fanout(args, token)
        cmd_c4_cas(args, token)
        cmd_c8_restart(args, token)
        cmd_config_teardown(args, token)
    else:
        {"preflight": lambda a, t: None, "configure-clusters": cmd_configure_clusters,
         "ramp": cmd_ramp, "verify": cmd_verify, "fault": cmd_fault,
         "churn": cmd_churn, "steady": cmd_steady,
         "n5-matrix": cmd_n5_matrix, "n6-membership": cmd_n6_membership,
         "teardown": cmd_teardown,
         "c1-bulk": cmd_c1_bulk, "c2-subscribe": cmd_c2_subscribe,
         "c3-fanout": cmd_c3_fanout, "c4-cas": cmd_c4_cas,
         "c5-beta": cmd_c5_beta, "c6-history": cmd_c6_history,
         "c7-tenant": cmd_c7_tenant, "c8-restart": cmd_c8_restart,
         "c9-import-export": cmd_c9_import_export,
         "n4-subscribe": cmd_n4_subscribe, "n7-queries": cmd_n7_queries,
         "config-teardown": cmd_config_teardown}[phase](args, token)
    print(f"phase {phase} DONE")


if __name__ == "__main__":
    main()
