#!/usr/bin/env python3
"""Generate deterministic service or config manifests for the scale harness.

Service (default): 500 services x 100 instances = 50,000. Services 0..149 are
persistent (15,000 instances; 75 TCP + 75 HTTP active-probed); services
150..499 are ephemeral (35,000 instances; heartbeat-governed). The same generator
supports smaller tiers (e.g. S2: 200 services x 100 instances = 20,000 with 60
persistent services). Persistent and ephemeral instances MUST NOT share a
service: upstream Nacos 3.3.1 and batata both enforce service-level polarity
(EphemeralClientOperationServiceImpl#batchRegisterInstance rejects a persistent
service).

Config (--kind config): deterministic namespace/group/dataId plan with a
1 KB / 10 KB / 64 KB payload mix, evenly sharded across workers.
"""

import argparse
import json


def write_configs(args):
    assert args.configs > 0 and args.workers > 0
    with open(args.out, "w") as f:
        for idx in range(args.configs):
            # Shard namespaces across workers (not by idx % workers, which
            # would put every public key on worker 0). One tenth of each
            # worker's keys stay in the default (public) namespace so SDK
            # config listeners, which bind to public, have 200 keys/worker at S2.
            bucket = idx // args.workers
            if args.namespaces == 1 or bucket % args.public_every == 0:
                ns = args.namespace
            else:
                ns = f"ns-{1 + bucket % (args.namespaces - 1):02d}"
            grp = (args.group if args.groups_per_ns == 1
                   else f"G-{idx // (args.workers * args.namespaces) % args.groups_per_ns:02d}")
            r = idx % 20
            size = 1024 if r < 16 else (10 * 1024 if r < 19 else 64 * 1024)
            marker = f"scale-config:{idx:05d}:v0\n"
            pad_line = f"# {idx:05d} " + "x" * 20 + "\n"
            content = (marker + pad_line * ((size // len(pad_line)) + 1))[:size]
            tags = args.tags or "scale=50k"
            if args.tag_gray_every and idx % args.tag_gray_every == 0:
                tags = f"{tags},env=gray"
            rec = {
                "index": idx,
                "namespace": ns,
                "group": grp,
                "dataId": f"scale-cfg-{idx:05d}.properties",
                "content": content,
                "type": "text",
                "configTags": tags,
                "payload_bytes": len(content),
                "worker": idx % args.workers,
            }
            f.write(json.dumps(rec, separators=(",", ":")) + "\n")
    print(f"wrote {args.configs} config records to {args.out}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--kind", choices=["service", "config", "mixed"], default="service")
    ap.add_argument("--out", required=True)
    ap.add_argument("--config-out", default="", help="config manifest path for --kind mixed")
    ap.add_argument("--services", type=int, default=500)
    ap.add_argument("--instances-per-service", type=int, default=100)
    ap.add_argument("--persistent-services", type=int, default=150)
    ap.add_argument("--workers", type=int, default=10)
    ap.add_argument("--ports-per-worker", type=int, default=10)
    ap.add_argument("--port-base", type=int, default=20000)
    ap.add_argument("--ip-base", default="10.90.0.11")
    ap.add_argument("--namespace", default="public")
    ap.add_argument("--group", default="DEFAULT_GROUP")
    ap.add_argument("--configs", type=int, default=1000)
    ap.add_argument("--namespaces", type=int, default=1)
    ap.add_argument("--public-every", type=int, default=10,
                    help="one in N namespace buckets stays in the public namespace (SDK listeners)")
    ap.add_argument("--groups-per-ns", type=int, default=10)
    ap.add_argument("--tags", default="", help="deterministic configTags value")
    ap.add_argument("--tag-gray-every", type=int, default=0,
                    help="append env=gray tag to every N-th config (0=disabled)")
    args = ap.parse_args()

    if args.kind in ("config", "mixed"):
        if args.kind == "mixed":
            assert args.config_out and args.config_out != args.out
            saved, args.out = args.out, args.config_out
            write_configs(args)
            args.out = saved
        else:
            write_configs(args)
    if args.kind == "config":
        return

    ip_prefix, ip_last = args.ip_base.rsplit(".", 1)
    ip_last = int(ip_last)
    assert args.workers * args.ports_per_worker == args.instances_per_service
    assert 0 < args.persistent_services < args.services, "both polarities required"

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
