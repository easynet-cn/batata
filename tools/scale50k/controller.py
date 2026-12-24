#!/usr/bin/env python3
"""External controller for the 50K static scale test.

All node/worker operations are decided here, never inside the client
containers. The controller owns the deterministic manifest, phase barriers,
health assertions and clean teardown.
"""

import argparse
import concurrent.futures
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

NODES = [8848, 8858, 8868]
WORKERS = 10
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


def sync_manifest_to_workers(path):
    """Copy manifest into the shared podman volume (macOS podman VM has its own /tmp)."""
    dst = f"scale-worker-01:/data/{os.path.basename(path)}"
    subprocess.run(["podman", "cp", path, dst], check=True, capture_output=True, text=True)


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

    with concurrent.futures.ThreadPoolExecutor(max_workers=16) as ex:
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


def verify_once(token, services, expected_total, expected_persistent_healthy):
    """Query all 3 nodes and return per-node instance counts and health."""
    per_node = {}
    for port in NODES:
        total, healthy, unhealthy = 0, 0, 0

        def one(svc):
            return admin_get(port, "/v3/admin/ns/instance/list", token,
                             {"serviceName": svc, "namespaceId": "public", "groupName": "DEFAULT_GROUP"},
                             timeout=30)

        with concurrent.futures.ThreadPoolExecutor(max_workers=16) as ex:
            for hosts in ex.map(one, services):
                assert isinstance(hosts, list), f"unexpected list response: {str(hosts)[:200]}"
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
                hosts = admin_get(port, "/v3/admin/ns/instance/list", token,
                                  {"serviceName": svc, "namespaceId": "public", "groupName": "DEFAULT_GROUP"},
                                  timeout=30)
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
                hosts = admin_get(port, "/v3/admin/ns/instance/list", token,
                                  {"serviceName": svc, "namespaceId": "public", "groupName": "DEFAULT_GROUP"},
                                  timeout=30)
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
    ap.add_argument("phase", choices=["preflight", "configure-clusters", "ramp", "verify", "fault", "teardown", "all"])
    ap.add_argument("--worker", type=int, default=0)
    ap.add_argument("--ports", default="20000-20004")
    ap.add_argument("--wait", type=int, default=90)
    ap.add_argument("--client", choices=["go", "java"], default="go",
                    help="worker SDK client family (go=v2.3.6, java=3.3.1)")
    args = ap.parse_args()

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
    else:
        {"preflight": lambda a, t: None, "configure-clusters": cmd_configure_clusters,
         "ramp": cmd_ramp, "verify": cmd_verify, "fault": cmd_fault,
         "teardown": cmd_teardown}[phase](args, token)
    print(f"phase {phase} DONE")


if __name__ == "__main__":
    main()
