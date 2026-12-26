#!/usr/bin/env python3
"""Generate a deterministic Consul scale manifest (JSONL) for tools/consul-scale.

Each record is assigned to `worker = index % workers`, so every worker can read
the same shared manifest and act only on its own shard.

Record kinds:
  service: {"kind":"service","index":i,"service":"svc-%05d","service_id":"...",
            "check":"ttl"|"http"|"tcp","worker":w,"probe_port":p,"probe_host":"consul-worker-WW"}
  kv:      {"kind":"kv","index":i,"key":"scale/kv/%08d","value":"...","worker":w}
  watcher: {"kind":"watcher","index":i,"type":"kv"|"service",
            "key":...,"service":...,"worker":w}
"""
from __future__ import annotations

import argparse
import json

PROBE_PORT_BASE = 21000
PORTS_PER_WORKER = 100


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--services", type=int, default=2000)
    ap.add_argument("--kv", type=int, default=5000)
    ap.add_argument("--watchers", type=int, default=200)
    ap.add_argument("--watch-kv", type=int, default=None,
                    help="KV watchers (default: half of --watchers)")
    ap.add_argument("--check-every", type=int, default=1,
                    help="every Nth service gets a health check; rest are check-less")
    ap.add_argument("--active-every", type=int, default=5,
                    help="every Nth checked service gets an active HTTP/TCP check; rest are TTL")
    ap.add_argument("--workers", type=int, default=10)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    if args.services < 0 or args.kv < 0 or args.watchers < 0 or args.workers < 1:
        raise SystemExit("negative count or zero workers")
    watch_kv = args.watchers // 2 if args.watch_kv is None else args.watch_kv
    watch_svc = args.watchers - watch_kv

    with open(args.out, "w") as f:
        for i in range(args.services):
            # Decouple check selection (`i % check_every`) from worker sharding
            # (`w`) when check_every shares a factor with workers; otherwise
            # e.g. check_every=10 with 10 workers puts every checked service
            # on worker 0 and concentrates all TTL keepalives on one agent.
            w = (i // args.check_every + i % args.check_every) % args.workers
            if i % args.check_every == 0:
                k = i // args.check_every
                if k % args.active_every == 0:
                    check = "http" if (k // args.active_every) % 2 == 0 else "tcp"
                else:
                    check = "ttl"
            else:
                check = "none"
            port = PROBE_PORT_BASE + w * PORTS_PER_WORKER + (i % PORTS_PER_WORKER)
            rec = {
                "kind": "service",
                "index": i,
                "service": f"scale-svc-{i:05d}",
                "service_id": f"scale-svc-{i:05d}-w{w:02d}",
                "check": check,
                "worker": w,
                "probe_host": f"consul-worker-{w + 1:02d}",
                "probe_port": port,
                "tags": ["scale", "env=gray" if i % 10 == 0 else "env=prod"],
            }
            f.write(json.dumps(rec, separators=(",", ":")) + "\n")

        for i in range(args.kv):
            w = i % args.workers
            rec = {
                "kind": "kv",
                "index": i,
                "key": f"scale/kv/{i:08d}",
                "value": f"scale-value-{i:08d}",
                "worker": w,
            }
            f.write(json.dumps(rec, separators=(",", ":")) + "\n")

        for i in range(watch_kv):
            w = i % args.workers
            rec = {
                "kind": "watcher",
                "index": i,
                "type": "kv",
                "key": f"scale/kv/{(i % max(args.kv, 1)):08d}",
                "worker": w,
            }
            f.write(json.dumps(rec, separators=(",", ":")) + "\n")

        for i in range(watch_svc):
            w = i % args.workers
            rec = {
                "kind": "watcher",
                "index": watch_kv + i,
                "type": "service",
                "service": f"scale-svc-{i % max(args.services, 1):05d}",
                "worker": w,
            }
            f.write(json.dumps(rec, separators=(",", ":")) + "\n")


if __name__ == "__main__":
    main()
