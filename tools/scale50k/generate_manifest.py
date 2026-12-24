#!/usr/bin/env python3
"""Generate the deterministic 50K static-load instance manifest.

Default Phase-1 split: 500 services x 100 instances = 50,000.
Services 0..149 are persistent (15,000 instances; 75 TCP + 75 HTTP active-probed);
services 150..499 are ephemeral (35,000 instances; heartbeat-governed).
Persistent and ephemeral instances MUST NOT share a service: upstream Nacos
3.3.1 and batata both enforce service-level polarity (EphemeralClientOperation
ServiceImpl#batchRegisterInstance rejects a persistent service).
"""

import argparse
import json


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", required=True)
    ap.add_argument("--services", type=int, default=500)
    ap.add_argument("--instances-per-service", type=int, default=100)
    ap.add_argument("--persistent-services", type=int, default=150)
    ap.add_argument("--workers", type=int, default=10)
    ap.add_argument("--ports-per-worker", type=int, default=10)
    ap.add_argument("--port-base", type=int, default=20000)
    ap.add_argument("--ip-base", default="10.90.0.11")
    ap.add_argument("--namespace", default="public")
    ap.add_argument("--group", default="DEFAULT_GROUP")
    args = ap.parse_args()

    ip_prefix, ip_last = args.ip_base.rsplit(".", 1)
    ip_last = int(ip_last)
    assert args.workers * args.ports_per_worker == args.instances_per_service
    assert args.persistent_services * args.instances_per_service == 15000
    assert (args.services - args.persistent_services) * args.instances_per_service == 35000

    with open(args.out, "w") as f:
        idx = 0
        for s in range(args.services):
            ephemeral = s >= args.persistent_services
            if ephemeral:
                cluster = "DEFAULT"
            else:
                half = args.persistent_services // 2
                cluster = "TCP-CLUSTER" if s < half else "HTTP-CLUSTER"
            for k in range(args.instances_per_service):
                worker = k % args.workers
                port = args.port_base + k // args.workers
                rec = {
                    "index": idx,
                    "service": f"svc-{s:04d}",
                    "group": args.group,
                    "namespace": args.namespace,
                    "cluster": cluster,
                    "ip": f"{ip_prefix}.{ip_last + worker}",
                    "port": port,
                    "ephemeral": ephemeral,
                    "worker": worker,
                }
                f.write(json.dumps(rec, separators=(",", ":")) + "\n")
                idx += 1
    print(f"wrote {idx} records to {args.out}")


if __name__ == "__main__":
    main()
