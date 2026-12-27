#!/usr/bin/env python3
"""External controller for the Consul large-scale upstream-vs-batata A/B harness.

Drives identical deterministic manifests and phases against either
`podman-compose.upstream.yml` (HashiCorp Consul 2.1.1) or
`podman-compose.scale.yml` (batata with Consul plugin), with no proxy in the
server data path. All assertions are on the public HTTP /v1/** API.
"""
from __future__ import annotations

import argparse
import concurrent.futures as cf
import json
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

PORT = 8500
WORKERS = 10
WORKER_PORT_BASE = 19901
TOKEN = ""


def env_or(key, default):
    import os
    v = os.environ.get(key)
    return v if v is not None else default


def headers(extra=None):
    h = {"Accept": "application/json"}
    if TOKEN:
        h["X-Consul-Token"] = TOKEN
    if extra:
        h.update(extra)
    return h


def request(port, method, path, params=None, body=None, timeout=120):
    q = urllib.parse.urlencode(params or {})
    url = f"http://127.0.0.1:{port}{path}" + (f"?{q}" if q else "")
    data = (body.encode() if isinstance(body, str) else json.dumps(body).encode()) if body is not None else None
    hdr = headers({"Content-Type": "application/json"} if body is not None else None)
    req = urllib.request.Request(url, data=data, headers=hdr, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8", errors="replace")
            meta = {
                "index": resp.headers.get("X-Consul-Index"),
                "content_hash": resp.headers.get("X-Consul-ContentHash"),
            }
            if not raw.strip():
                return {}, meta
            try:
                return json.loads(raw), meta
            except Exception:
                return raw, meta
    except urllib.error.HTTPError as e:
        raise RuntimeError(f"HTTP {e.code} {method} {path}: {e.read()[:400].decode(errors='replace')}")
    except Exception as e:
        raise RuntimeError(f"{method} {path}: {e}")


def worker_req(idx, method, path, body=None, timeout=2400):
    return request(WORKER_PORT_BASE + idx, method, path, body=body, timeout=timeout)[0]


def worker_all(method, path, body=None, timeout=2400):
    with cf.ThreadPoolExecutor(max_workers=WORKERS) as ex:
        futs = {i: ex.submit(worker_req, i, method, path, body, timeout) for i in range(WORKERS)}
        return {i: f.result() for i, f in futs.items()}


def podman(*args, check=False):
    p = subprocess.run(["podman", *args], capture_output=True, text=True)
    if check and p.returncode != 0:
        raise RuntimeError(f"podman {' '.join(args)}: {p.stderr.strip()[:400]}")
    return p.stdout.strip()


def load_manifest(path):
    out = {"service": [], "kv": [], "watcher": []}
    with open(path) as f:
        for line in f:
            line = line.strip()
            if not line:
                continue
            r = json.loads(line)
            out[r["kind"]].append(r)
    return out


def copy_manifest(path):
    # All workers share the named volume consul-scale-data:/data.
    podman("cp", path, "consul-worker-01:/data/manifest.jsonl", check=True)


def catalog_scale_services():
    d, _ = request(PORT, "GET", "/v1/catalog/services")
    if not isinstance(d, dict):
        return 0
    return sum(1 for k in d if k.startswith("scale-svc-"))


def kv_scale_keys():
    try:
        d, _ = request(PORT, "GET", "/v1/kv/scale/", {"recurse": "", "keys": ""})
    except RuntimeError as e:
        if "HTTP 404" in str(e):
            return 0
        raise
    return len(d) if isinstance(d, list) else 0


def health_states():
    out = {}
    for state in ("passing", "critical", "warning"):
        d, _ = request(PORT, "GET", f"/v1/health/state/{state}")
        out[state] = [c for c in (d or []) if isinstance(c, dict)
                      and str(c.get("CheckID", "")).startswith("service:scale-svc-")]
    return out


def numeric_peak(values, unit_tokens):
    best = 0.0
    for s in values:
        if not s:
            continue
        for tok in unit_tokens:
            s = s.replace(tok, "")
        m = re.search(r"([0-9]+(?:\.[0-9]+)?)", s)
        if m:
            best = max(best, float(m.group(1)))
    return best


def container_stats():
    out = podman("stats", "--no-stream", "--format",
                 "{{.Name}}|{{.CPUPerc}}|{{.MemUsage}}")
    res = {}
    for line in out.splitlines():
        parts = line.split("|")
        if len(parts) < 3 or not parts[0].startswith(("consul-server", "consul-worker-")):
            continue
        name = parts[0]
        prev = res.setdefault(name, {"cpu": [], "mem": []})
        prev["cpu"].append(parts[1])
        prev["mem"].append(parts[2].split("/")[0].strip())
    peak = {}
    for k, v in res.items():
        peak[k] = {
            "peak_cpu": numeric_peak(v["cpu"], ["%"]),
            "peak_mem_mb": round(numeric_peak(v["mem"], ["MiB", "MB", "GiB", "GB"]), 1),
        }
        if any("GB" in x or "GiB" in x for x in v["mem"]):
            peak[k]["peak_mem_mb"] = round(peak[k]["peak_mem_mb"] * 1024, 1)
    return peak


def data_dir_kb(target):
    path = "/consul/data" if target == "upstream" else "/app/data"
    raw = podman("exec", "consul-server", "du", "-sk", path)
    try:
        return int(raw.split()[0])
    except Exception:
        return 0


def emit(phase, data):
    print(f"{phase}: {json.dumps(data, separators=(',', ':'))}", flush=True)


def wait_until(pred, timeout, label, interval=1.0):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            res = pred()
            ok_flag, last = (res[0], res[1]) if isinstance(res, tuple) else (bool(res), res)
            if ok_flag:
                return True, last
        except Exception as e:
            last = str(e)
        time.sleep(interval)
    raise RuntimeError(f"timed out waiting for {label}; last={last}")


def cmd_preflight(args):
    ok, leader = wait_until(
        lambda: (request(PORT, "GET", "/v1/status/leader")[0] or "").strip() != "",
        60, "consul leader")
    ok2, _ = wait_until(
        lambda: all(worker_req(i, "GET", "/stats")["worker"] == i for i in range(WORKERS)),
        60, "workers")
    emit("preflight", {"leader": leader, "workers_ok": ok2})


def cmd_ramp(args):
    copy_manifest(args.manifest)
    t0 = time.time()
    st = worker_all("POST", "/ramp", {"kind": "all", "concurrency": args.concurrency})
    elapsed = time.time() - t0
    exp_svc = args.services
    exp_kv = args.kv
    ok, counts = wait_until(
        lambda: (catalog_scale_services() >= exp_svc and kv_scale_keys() >= exp_kv,
                 {"services": catalog_scale_services(), "kv": kv_scale_keys()}),
        args.wait, f"ramp convergence (services={exp_svc}, kv={exp_kv})", interval=2.0)
    watches = worker_all("POST", "/watch-start", {"limit": args.watchers or 0})
    emit("ramp", {
        "ok": ok,
        "elapsed_s": round(elapsed, 2),
        "services": counts["services"],
        "kv": counts["kv"],
        "services_err": sum(v.get("services_err", 0) for v in st.values()),
        "kv_err": sum(v.get("kv_err", 0) for v in st.values()),
        "watchers_started": sum(v.get("watches", 0) for v in watches.values()),
        "register_p99_ms": max(v.get("register_p99_ms", 0) for v in st.values()),
        "errors": [e for v in st.values() for e in (v.get("errors") or [])][:10],
    })


def timed_queries(n=120):
    lat = []
    for i in range(n):
        svc = f"scale-svc-{i % 100:05d}"
        t0 = time.time()
        request(PORT, "GET", "/v1/health/service/" + svc, {"passing": "true"})
        lat.append((time.time() - t0) * 1000)
        t0 = time.time()
        request(PORT, "GET", "/v1/catalog/service/" + svc)
        lat.append((time.time() - t0) * 1000)
    lat.sort()
    return round(lat[int(len(lat) * 0.5)], 3), round(lat[int(len(lat) * 0.99)], 3)


def cmd_steady(args):
    sec = args.steady_sec
    disk0 = data_dir_kb(args.target)
    stats_peak = {}
    probes = 0
    # Seed from the initial /stats snapshot so TTL ticks landing in the first
    # polling interval are not dropped; with TTL_KEEPALIVE_SEC=30s and a 30s
    # steady window, skipping the first 5s could omit a whole tick and make
    # ttl/s differ by a factor of 2 between sides purely from phase alignment.
    prev_ttl = sum(v.get("ttl_ok", 0) for v in worker_all("GET", "/stats").values())
    q50s, q99s = [], []
    t_end = time.time() + sec
    while time.time() < t_end:
        st = container_stats()
        for k, v in st.items():
            p = stats_peak.setdefault(k, {"peak_cpu": 0.0, "peak_mem_mb": 0.0})
            p["peak_cpu"] = max(p["peak_cpu"], v["peak_cpu"])
            p["peak_mem_mb"] = max(p["peak_mem_mb"], v["peak_mem_mb"])
        ws = worker_all("GET", "/stats")
        cur_ttl = sum(v.get("ttl_ok", 0) for v in ws.values())
        probes += max(0, cur_ttl - prev_ttl)
        prev_ttl = cur_ttl
        q50, q99 = timed_queries(20)
        q50s.append(q50)
        q99s.append(q99)
        time.sleep(5)
    sampled_s = max(sec, 1)
    emit("steady", {
        "duration_s": sec,
        "query_p50_ms": round(sorted(q50s)[len(q50s) // 2], 3),
        "query_p99_ms": max(q99s),
        "ttl_updates": probes,
        "ttl_updates_per_s": round(probes / sampled_s, 1),
        "watch_events": sum(v.get("watch_events", 0) for v in worker_all("GET", "/stats").values()),
        "index_regressions": sum(v.get("index_regressions", 0) for v in worker_all("GET", "/stats").values()),
        "disk_kb_start": disk0,
        "disk_kb_end": data_dir_kb(args.target),
        "nodes": stats_peak,
        "warnings": [],
    })


def cmd_churn(args):
    t0 = time.time()
    st = worker_all("POST", "/churn", {
        "fraction": 0.05,
        "kv_updates": max(1, args.kv // (WORKERS * 20)),
        "concurrency": args.concurrency,
    })
    elapsed = time.time() - t0
    ok, counts = wait_until(
        lambda: (catalog_scale_services() >= args.services and kv_scale_keys() >= args.kv,
                 {"services": catalog_scale_services(), "kv": kv_scale_keys()}),
        args.wait, "churn convergence", interval=2.0)
    emit("churn", {
        "ok": ok,
        "elapsed_s": round(elapsed, 2),
        "services": counts["services"],
        "register_p99_ms": max(v.get("register_p99_ms", 0) for v in st.values()),
        "services_err": sum(v.get("services_err", 0) for v in st.values()),
        "kv_err": sum(v.get("kv_err", 0) for v in st.values()),
    })


def cmd_watch_probe(args):
    put_ms = []
    for _ in range(args.probe_rounds):
        ts = str(time.time_ns())
        t0 = time.monotonic()
        request(PORT, "PUT", "/v1/kv/scale/wake-probe", body=ts)
        put_ms.append((time.monotonic() - t0) * 1000)
        time.sleep(0.5)
    time.sleep(2)
    ws = worker_all("GET", "/stats")
    put_ms.sort()
    emit("watch-probe", {
        "rounds": args.probe_rounds,
        "wake_events": sum(v.get("wake_events", 0) for v in ws.values()),
        "wake_p50_ms": max(v.get("wake_p50_ms", 0) for v in ws.values()),
        "wake_p95_ms": max(v.get("wake_p95_ms", 0) for v in ws.values()),
        "wake_p99_ms": max(v.get("wake_p99_ms", 0) for v in ws.values()),
        # Separates controller→server PUT cost from server→watcher wake plus
        # Go worker scheduling, which dominated C1's max-over-workers latency.
        "put_p50_ms": round(put_ms[len(put_ms) // 2], 3) if put_ms else 0,
        "put_p99_ms": round(put_ms[min(len(put_ms) - 1, int(len(put_ms) * 0.99))], 3) if put_ms else 0,
        "index_regressions": sum(v.get("index_regressions", 0) for v in ws.values()),
        "watch_err": sum(v.get("watch_err", 0) for v in ws.values()),
    })


def cmd_n5_matrix(args):
    # Pick one active HTTP and one active TCP target from each worker.
    m = load_manifest(args.manifest)
    active = {}
    for r in m["service"]:
        if r["check"] in ("http", "tcp"):
            key = (r["worker"], r["check"])
            active.setdefault(key, r)
    active_ids = {"service:" + r["service_id"] for r in active.values()}
    ttl_worker = min((r["worker"] for r in m["service"] if r["check"] == "ttl"), default=0)
    ttl_ids = {"service:" + r["service_id"] for r in m["service"]
               if r["worker"] == ttl_worker and r["check"] == "ttl"}
    cases = {}
    for mode in ("503", "500", "slow", "down", "ttl_fail"):
        t0 = time.time()
        target_ids = ttl_ids if mode == "ttl_fail" else active_ids
        if mode == "ttl_fail":
            worker_req(ttl_worker, "POST", "/ttl-mode", {"mode": "fail"})
        else:
            for (w, _), r in active.items():
                worker_req(w, "POST", "/mode", {
                    "mode": "sick" if mode == "500" else mode,
                    "delay_ms": args.delay_ms,
                })
        def is_critical(ids=target_ids):
            crit = {c["CheckID"] for c in health_states()["critical"]}
            hit = len(crit & ids)
            return hit > 0, hit
        ok_crit, n_crit = wait_until(is_critical, args.fault_wait, f"critical on {mode}", interval=0.5)
        # Recover
        if mode == "ttl_fail":
            worker_req(ttl_worker, "POST", "/ttl-mode", {"mode": "pass"})
        else:
            for w in sorted({w for w, _ in active}):
                worker_req(w, "POST", "/mode", {"mode": "ok"})
        def recovered(ids=target_ids):
            crit = {c["CheckID"] for c in health_states()["critical"]}
            return len(crit & ids) == 0, len(crit & ids)
        ok_rec, rem = wait_until(recovered, args.fault_wait, f"recovery after {mode}", interval=0.5)
        cases[mode] = {"critical_ok": ok_crit, "critical_targets": n_crit,
                       "recovery_ok": ok_rec, "remaining_critical": rem,
                       "seconds": round(time.time() - t0, 2)}
    emit("n5-matrix", cases)


def cmd_n6_membership(args):
    svc0 = catalog_scale_services()
    m = load_manifest(args.manifest)
    active_by_worker = {}
    for r in m["service"]:
        if r["check"] in ("http", "tcp"):
            active_by_worker.setdefault(r["worker"], []).append(r)
    victim = max(active_by_worker, key=lambda w: len(active_by_worker[w]))
    victim_ids = {"service:" + r["service_id"] for r in active_by_worker[victim]}
    container = f"consul-worker-{victim + 1:02d}"
    podman("stop", container, check=True)
    ok_down, _ = wait_until(
        lambda: (len({c["CheckID"] for c in health_states()["critical"]} & victim_ids) > 0,
                 len({c["CheckID"] for c in health_states()["critical"]} & victim_ids)),
        args.fault_wait, f"{container} probe failures", interval=2.0)
    podman("start", container, check=True)
    ok_up, _ = wait_until(
        lambda: (catalog_scale_services() >= svc0 and len(health_states()["critical"]) == 0,
                 {"services": catalog_scale_services(), "critical": len(health_states()["critical"])}),
        args.wait, "post-rejoin convergence", interval=2.0)
    emit("n6-membership", {"before_services": svc0, "down_detected": ok_down,
                           "rejoin_ok": ok_up, "after_services": catalog_scale_services()})


def cmd_teardown(args):
    t0 = time.time()
    td = worker_all("POST", "/teardown")
    errs = [e for v in td.values() for e in (v.get("errors") or [])][:10]
    try:
        ok, counts = wait_until(
            lambda: (catalog_scale_services() == 0 and kv_scale_keys() == 0,
                     {"services": catalog_scale_services(), "kv": kv_scale_keys()}),
            args.wait, "teardown convergence", interval=2.0)
    except RuntimeError as e:
        print(f"teardown worker errors: {errs}", flush=True)
        raise e
    emit("teardown", {"ok": ok, "services": counts["services"], "kv": counts["kv"],
                      "elapsed_s": round(time.time() - t0, 2), "errors": errs})


def main():
    global TOKEN
    ap = argparse.ArgumentParser()
    ap.add_argument("--manifest", required=True)
    ap.add_argument("--services", type=int, default=2000)
    ap.add_argument("--kv", type=int, default=5000)
    ap.add_argument("--watchers", type=int, default=200)
    ap.add_argument("--concurrency", type=int, default=64)
    ap.add_argument("--wait", type=int, default=180)
    ap.add_argument("--steady-sec", type=int, default=60)
    ap.add_argument("--fault-wait", type=int, default=90)
    ap.add_argument("--delay-ms", type=int, default=4000)
    ap.add_argument("--probe-rounds", type=int, default=30)
    ap.add_argument("--acl", choices=["acl-off", "acl-on"], default="acl-off")
    ap.add_argument("--target", choices=["upstream", "batata"], required=True)
    ap.add_argument("phase", choices=["preflight", "ramp", "steady", "churn",
                                      "watch-probe", "n5-matrix", "n6-membership", "teardown"])
    args = ap.parse_args()
    TOKEN = env_or("CONSUL_HTTP_TOKEN", "root" if args.acl == "acl-on" else "")
    getattr(sys.modules[__name__], "cmd_" + args.phase.replace("-", "_"))(args)


if __name__ == "__main__":
    main()
