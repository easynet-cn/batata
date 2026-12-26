#!/usr/bin/env python3
"""Controller for the Apollo large-scale upstream-vs-batata A/B harness.

Generates isolated compose projects from compat/apollo/sdk-ab/scripts/gen_compose.py
and drives identical deterministic workloads with bin/apollo-scale-driver.
No proxy sits in the batata data path; upstream uses the pure path-routing proxy
required by its split config/admin/portal services.
"""
from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HERE = Path(__file__).resolve().parent
GEN = ROOT / "compat/apollo/sdk-ab/scripts/gen_compose.py"
DRIVER = HERE / "bin/apollo-scale-driver"
DATA = ROOT / "data/apollo-scale"

PORTS = {"upstream": 19310, "batata": 19311}
PROJECTS = {"upstream": "apolloscale-up", "batata": "apolloscale-bat"}
SERVER_CONTAINERS = {
    "upstream": "apolloscale-up-config-1",
    "batata": "apolloscale-bat-batata-1",
}


def run(cmd, **kwargs):
    return subprocess.run(cmd, text=True, capture_output=True, **kwargs)


def compose_file(target: str, port: int) -> Path:
    work = DATA / target
    work.mkdir(parents=True, exist_ok=True)
    sql_dir = work / "sql"
    cfg_dir = work / "config"
    # Reuse the exact upstream SQL seeds + consumer token used by sdk-ab.
    sys.path.insert(0, str(GEN.parent))
    import importlib.util
    spec = importlib.util.spec_from_file_location("apollo_sdkab_gen", GEN)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    portal_env = mod.sql_seed(sql_dir, cfg_dir)
    out = work / "compose.yml"
    args = ["python3", str(GEN), "baseline" if target == "upstream" else "batata", str(out)]
    r = run(args)
    if r.returncode != 0:
        raise RuntimeError(f"gen_compose failed: {r.stderr}")
    return out, portal_env


def compose_cmd(target: str, port: int, *extra):
    out, portal_env = compose_file(target, port)
    env = os.environ.copy()
    env.update({
        "COMPOSE_PROJECT_NAME": PROJECTS[target],
        "APOLLO_PORT": str(port),
        "PORTAL_ENV_CONFIG": portal_env,
        "CAPTURE_DIR": str(DATA / target / "captures"),
        "BATATA_IMAGE": env.get("BATATA_IMAGE", "batata-compat:local"),
    })
    (DATA / target / "captures").mkdir(parents=True, exist_ok=True)
    cmd = ["podman", "compose", "-p", PROJECTS[target], "-f", str(out), *extra]
    return run(cmd, env=env), env


def container_stats(container: str):
    r = run(["podman", "stats", "--no-stream", "--format",
             "{{.CPUPerc}}\t{{.MemUsage}}", container])
    if r.returncode != 0 or not r.stdout.strip():
        return {}
    line = r.stdout.strip().splitlines()[0].split("\t")
    if len(line) < 2:
        return {}
    cpu = float(re.sub(r"[^0-9.]", "", line[0]) or 0)
    mem_part = line[1].split()[0]
    mem_val, unit = re.match(r"([0-9.]+)([A-Za-z]+)", mem_part).groups()
    factor = {"B": 1 / (1024 * 1024), "KiB": 1 / 1024, "MiB": 1, "GiB": 1024}.get(unit, 1)
    return {"cpu": cpu, "mem_mb": round(float(mem_val) * factor, 1)}


def stats_sampler(container: str, interval: float = 5.0):
    stop = False
    samples = []

    def loop():
        while not stop:
            s = container_stats(container)
            if s:
                samples.append(s)
            time.sleep(interval)

    import threading
    t = threading.Thread(target=loop, daemon=True)
    t.start()

    def finish():
        nonlocal stop
        stop = True
        t.join(timeout=interval + 1)
        if not samples:
            return {}
        return {
            "peak_cpu": round(max(x["cpu"] for x in samples), 2),
            "peak_mem_mb": round(max(x["mem_mb"] for x in samples), 1),
            "samples": len(samples),
        }

    return finish


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--target", choices=list(PORTS), required=True)
    ap.add_argument("--port", type=int, default=0)
    ap.add_argument("--apps", type=int, default=100)
    ap.add_argument("--ns-per-app", type=int, default=10)
    ap.add_argument("--items-per-ns", type=int, default=10)
    ap.add_argument("--watchers", type=int, default=1000)
    ap.add_argument("--concurrency", type=int, default=32)
    ap.add_argument("--steady-sec", type=int, default=30)
    ap.add_argument("--churn-count", type=int, default=50)
    ap.add_argument("--rounds", type=int, default=20)
    ap.add_argument("--out", default="")
    ap.add_argument("command", choices=["compose-up", "compose-down", "preflight", "ramp",
                                        "steady", "churn", "watch-probe", "teardown"])
    args = ap.parse_args()
    port = args.port or PORTS[args.target]

    if args.command in ("compose-up", "compose-down"):
        if args.command == "compose-up":
            services = ["batata"] if args.target == "batata" else ["mysql", "config", "admin", "portal", "proxy"]
            r, _ = compose_cmd(args.target, port, "up", "-d", *services)
        else:
            r, _ = compose_cmd(args.target, port, "down", "-v", "--remove-orphans")
        print(r.stdout.strip() or r.stderr.strip() or f"{args.command} rc={r.returncode}", flush=True)
        sys.exit(r.returncode)

    if not DRIVER.exists():
        raise SystemExit(f"driver missing: {DRIVER}; run `go build -o bin/apollo-scale-driver ./cmd/apollo-scale-driver`")
    driver_args = [
        str(DRIVER), "-url", f"http://127.0.0.1:{port}",
        "-apps", str(args.apps), "-ns-per-app", str(args.ns_per_app),
        "-items-per-ns", str(args.items_per_ns), "-watchers", str(args.watchers),
        "-concurrency", str(args.concurrency), "-steady-sec", str(args.steady_sec),
        "-churn-count", str(args.churn_count), "-rounds", str(args.rounds),
        "-manifest-out", str(DATA / args.target / "manifest.json"),
        args.command,
    ]
    out_dir = Path(args.out) if args.out else DATA / args.target
    out_dir.mkdir(parents=True, exist_ok=True)
    finish_stats = None
    if args.command == "steady":
        finish_stats = stats_sampler(SERVER_CONTAINERS[args.target])
    r = run(driver_args)
    line = r.stdout.strip().splitlines()[-1] if r.stdout.strip() else "{}"
    try:
        result = json.loads(line)
    except json.JSONDecodeError:
        result = {"ok": False, "raw": r.stdout, "stderr": r.stderr}
    if finish_stats:
        result["server"] = finish_stats()
    (out_dir / f"{args.target}-{args.command}.json").write_text(json.dumps(result, indent=2))
    print(f"{args.command} rc={r.returncode} {json.dumps(result, ensure_ascii=False)}", flush=True)
    sys.exit(r.returncode)


if __name__ == "__main__":
    main()
