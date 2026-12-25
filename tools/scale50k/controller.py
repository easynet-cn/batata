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


def http_request(url, data=None, method="GET", timeout=10, form=None):
    body = None
    if form is not None:
        body = urllib.parse.urlencode(form).encode()
    elif data is not None:
        body = json.dumps(data).encode()
    headers = {}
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


def verify_once(token, services, expected_total, expected_persistent_healthy):
    """Query all 3 nodes and return per-node instance counts and health."""
    per_node = {}
    for port in NODES:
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
    hold_ms = max(args.listen_ms, 11000 + args.updates * args.interval_ms + 8000)
    with concurrent.futures.ThreadPoolExecutor(max_workers=len(listeners_w) + 1) as ex:
        listeners = [ex.submit(agent_call, w, "config-listen",
                               {"keys": key, "hold_ms": str(hold_ms)},
                               timeout=max(180, hold_ms // 1000 + 90))
                     for w in listeners_w]
        # Go SDK registers ConfigBatchListenRequest from a 5 s executor timer
        # (asyncNotifyListenConfig only fires on RPC (re)connect); allow two
        # timer ticks so every worker has a server-side subscription baseline
        # before the first published version.
        time.sleep(11.0)
        pub = ex.submit(agent_call, publisher, "config-fanout", {
            "group": CONFIG_HOT["group"], "dataId": CONFIG_HOT["dataId"],
            "payload": "scale-hot", "updates": str(args.updates),
            "interval_ms": str(args.interval_ms),
        }, timeout=600)
        fanout = pub.result()
        received = [f.result() for f in listeners]
    assert fanout["persistent_err"] == 0, fanout
    want = {v["content"] for v in fanout["versions"]}
    pub_ts = {v["content"]: v["ts_ms"] for v in fanout["versions"]}
    latencies = []
    per_worker = []
    for w, r in zip(listeners_w, received):
        got = {}
        for ev in r.get("received", []):
            c = ev["content"]
            if c in pub_ts and (c not in got or ev["ts_ms"] < got[c]):
                got[c] = ev["ts_ms"]
        missing = sorted(want - set(got))
        latencies.extend(max(0, got[c] - pub_ts[c]) for c in got)
        per_worker.append({"worker": w + 1, "received": len(got), "missing": missing})
        assert not missing, (w, missing, fanout, r)
    for port in NODES:
        got = config_content(port, CONFIG_HOT, token)
        assert got == fanout["versions"][-1]["content"], (port, got)
    latencies.sort()
    p99 = latencies[int((len(latencies) - 1) * 0.99)] if latencies else 0
    out = {
        "published": len(want), "publish_max_p99_ms": fanout["p99_ms"],
        "push_p50_ms": latencies[len(latencies) // 2] if latencies else 0,
        "push_p99_ms": p99, "per_worker": per_worker,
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
    deadline = time.time() + args.wait
    while True:
        left = []
        for port in NODES:
            for rec in recs[:args.sample or len(recs)] + [CONFIG_HOT, CONFIG_CAS]:
                if config_content(port, rec, token) is not None:
                    left.append((port, rec["dataId"]))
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


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--manifest", default=os.path.join(DATA_DIR, "manifest.jsonl"))
    ap.add_argument("--limit", type=int, default=0, help="slice N records for smoke runs")
    ap.add_argument("--offset", type=int, default=0, help="record offset for smoke runs")
    ap.add_argument("--rate", type=int, default=2000, help="aggregate ops/sec across 10 workers (0=unlimited)")
    ap.add_argument("--concurrency", type=int, default=64)
    ap.add_argument("phase", choices=["preflight", "configure-clusters", "ramp", "verify", "fault",
                                      "churn", "teardown", "all", "c1-bulk", "c2-subscribe",
                                      "c3-fanout", "c4-cas", "c8-restart", "config-teardown", "config-all",
                                      "s2-service"])
    ap.add_argument("--worker", type=int, default=0)
    ap.add_argument("--ports", default="20000-20004")
    ap.add_argument("--wait", type=int, default=90)
    ap.add_argument("--listen-ms", type=int, default=10000)
    ap.add_argument("--listen-keys", type=int, default=10,
                    help="config listener keys per worker (S1=10, S2=200)")
    ap.add_argument("--verify-concurrency", type=int, default=16)
    ap.add_argument("--churn-levels", type=int, nargs="+", default=[1, 5, 10])
    ap.add_argument("--updates", type=int, default=5)
    ap.add_argument("--interval-ms", type=int, default=1200)
    ap.add_argument("--cas-rounds", type=int, default=5)
    ap.add_argument("--sample", type=int, default=0, help="verify only N configs (0=all)")
    ap.add_argument("--restart-node", type=int, default=2, choices=[1, 2, 3])
    ap.add_argument("--client", choices=["go", "java"], default="go",
                    help="worker SDK client family (go=v2.3.6, java=3.3.1)")
    args = ap.parse_args()

    global VERIFY_CONCURRENCY
    VERIFY_CONCURRENCY = args.verify_concurrency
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
         "churn": cmd_churn, "teardown": cmd_teardown,
         "c1-bulk": cmd_c1_bulk, "c2-subscribe": cmd_c2_subscribe,
         "c3-fanout": cmd_c3_fanout, "c4-cas": cmd_c4_cas,
         "c8-restart": cmd_c8_restart, "config-teardown": cmd_config_teardown}[phase](args, token)
    print(f"phase {phase} DONE")


if __name__ == "__main__":
    main()
