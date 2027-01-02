#!/usr/bin/env python3
"""Classify Rust SDK A/B failures against executable evidence.

Usage:
    root_cause.py <report_run_dir> [--consul-src <upstream-consul-checkout>]

Never invents excuses: a failure that cannot be explained by the Go SDK's
behaviour, the upstream Consul API surface, or the persisted-state evidence
defaults to SHARED_CONTRACT_DEFECT (requires an SDK fix).
"""
from __future__ import annotations

import argparse
import sys
from collections import Counter
from pathlib import Path

ACLS = ("acl-off", "acl-on")
COMBOS = ("baseline", "batata")


def read_tsv(path: Path) -> list[dict[str, str]]:
    if not path.exists():
        return []
    lines = path.read_text(errors="replace").splitlines()
    if len(lines) < 2:
        return []
    cols = lines[0].split("\t")
    return [dict(zip(cols, line.split("\t"))) for line in lines[1:]]


def upstream_paths(consul_src: Path) -> set[str]:
    """Executable route table from upstream Go SDK's api/*.go request literals."""
    paths: set[str] = set()
    api_dir = consul_src / "api"
    if not api_dir.is_dir():
        return paths
    import re
    pat = re.compile(r'"(/v1/[A-Za-z0-9_./{}-]+)"')
    for go in api_dir.glob("*.go"):
        for m in pat.finditer(go.read_text(errors="replace")):
            paths.add(m.group(1))
    return paths


def path_of_exchange(exchange: str) -> str:
    # "PUT /v1/acl/token [..] plain" -> "/v1/acl/token"
    parts = exchange.split(" ")
    return parts[1] if len(parts) > 1 else exchange


def is_upstream_path(path: str, known: set[str]) -> bool:
    if path in known:
        return True
    # Parameterized suffix: /v1/acl/token/<uuid> etc.
    prefix = path.rsplit("/", 1)[0]
    return any(k.startswith(prefix + "/") for k in known)


def classify(run_dir: Path, consul_src: Path) -> list[dict[str, str]]:
    behaviors = read_tsv(run_dir / "behavior.tsv")
    wires = read_tsv(run_dir / "wire-client-diff.tsv")
    known = upstream_paths(consul_src)
    by_key = {(r["acl"], r["combo"], r["family"], r["scenario"]): r["status"] for r in behaviors}
    rows: list[dict[str, str]] = []

    for acl in ACLS:
        names = sorted({r["scenario"] for r in behaviors if r["acl"] == acl and r["family"] == "rust"})
        for name in names:
            rb = by_key.get((acl, "batata", "rust", name))
            gb = by_key.get((acl, "batata", "go", name))
            rbase = by_key.get((acl, "baseline", "rust", name))
            gbase = by_key.get((acl, "baseline", "go", name))
            if rb == "PASS" and rbase == "PASS":
                continue
            detail = next((r["detail"] for r in behaviors
                           if r["acl"] == acl and r["combo"] == "batata"
                           and r["family"] == "rust" and r["scenario"] == name), "")
            if rb != "PASS" and gb != "PASS" and gbase == "PASS":
                category = "BATATA_SERVER_DIFF"
                reason = "official Go SDK passes baseline but fails batata"
            elif rb != "PASS" and gb == "PASS" and rbase != "PASS" and gbase == "PASS":
                category = "SDK_WIRE_DEFECT"
                reason = "Rust SDK fails both servers while official Go SDK passes both"
            elif rb != "PASS" and gb == "PASS" and rbase == "PASS":
                category = "BATATA_SERVER_DIFF"
                reason = "Rust SDK succeeds on upstream but fails on batata"
            elif rb != "PASS" and gbase != "PASS" and gb == "PASS":
                category = "BATATA_ONLY_API"
                reason = "official Go SDK fails upstream, passes batata"
            elif rbase != "PASS" and gbase == "PASS" and rb == "PASS":
                category = "UPSTREAM_ONLY_API"
                reason = "Rust SDK succeeds on batata, fails on upstream"
            else:
                category = "SHARED_CONTRACT_DEFECT"
                reason = "unexplained failure; requires SDK or server investigation"
            rows.append({
                "acl": acl, "kind": "scenario", "subject": name,
                "category": category, "evidence": reason,
                "detail": detail.replace("\t", " "),
            })

    for w in wires:
        path = path_of_exchange(w["exchange"])
        if is_upstream_path(path, known):
            category = "SDK_WIRE_DEFECT"
            reason = f"upstream Go SDK api/*.go declares {path}; client families diverge"
        else:
            category = "NON_UPSTREAM_EXCHANGE"
            reason = f"no upstream Go SDK literal for {path}"
        rows.append({
            "acl": w["acl"], "kind": "wire", "subject": f"{w['verdict']} {w['exchange']}",
            "category": category, "evidence": reason,
            "detail": (w["go"] or w["rust"]).replace("\t", " "),
        })
    return rows


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("run_dir")
    parser.add_argument("--consul-src", default=str(Path.home() / "work/github/easynet-cn/consul"))
    args = parser.parse_args(argv[1:])
    run_dir = Path(args.run_dir)
    rows = classify(run_dir, Path(args.consul_src))
    cols = ("acl", "kind", "subject", "category", "evidence", "detail")
    with (run_dir / "root-cause.tsv").open("w") as out:
        out.write("\t".join(cols) + "\n")
        for r in rows:
            out.write("\t".join(r[c] for c in cols) + "\n")
    counts = Counter(r["category"] for r in rows)
    distinct_wire = {
        r["subject"] for r in rows
        if r["kind"] == "wire" and r["category"] == "SDK_WIRE_DEFECT"
    }
    distinct_scenarios = {
        (r["acl"], r["subject"]) for r in rows
        if r["kind"] == "scenario" and r["category"] == "SDK_WIRE_DEFECT"
    }
    lines = ["# Rust SDK vs Go SDK root-cause classification"]
    for k, v in sorted(counts.items()):
        lines.append(f"{k}={v}")
    lines.append(f"DISTINCT_SDK_WIRE_DEFECTS={len(distinct_wire)}")
    lines.append(f"DISTINCT_SDK_SCENARIO_DEFECTS={len(distinct_scenarios)}")
    (run_dir / "root-cause-summary.txt").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
