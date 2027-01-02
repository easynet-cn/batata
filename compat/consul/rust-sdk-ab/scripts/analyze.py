#!/usr/bin/env python3
"""Analyze Rust SDK vs official Go SDK scenario logs, timings and C2S wire.

Usage:
    analyze.py <report_run_dir>

Inputs (per acl/combo under <report_run_dir>):
    rust-scenario.log   SCENARIO|... / TIMING|... / SUMMARY|...
    go-scenario.log     same, from compat/consul/sdk-diff/scenarios/main.go
    captures/go.jsonl   proxy C2S/S2C capture for the Go driver
    captures/consul-http.jsonl  proxy C2S/S2C capture for the Rust driver

Outputs under <report_run_dir>:
    behavior.tsv / behavior-summary.txt
    latency.tsv / latency-summary.txt
    wire-client-diff.tsv / wire-client-summary.txt
"""
from __future__ import annotations

import sys
from collections import Counter, defaultdict
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parent
SDK_DIFF_SCRIPTS = SCRIPTS.parents[1] / "sdk-diff" / "scripts"
sys.path.insert(0, str(SDK_DIFF_SCRIPTS))
import analyze as wire  # noqa: E402

ACLS = ("acl-off", "acl-on")
COMBOS = ("baseline", "batata")
FAMILIES = ("rust", "go")


def parse_log(path: Path) -> tuple[dict[str, tuple[str, str]], dict[str, int]]:
    scenarios: dict[str, tuple[str, str]] = {}
    timings: dict[str, int] = {}
    if not path.exists():
        return scenarios, timings
    for line in path.read_text(errors="replace").splitlines():
        parts = line.split("|", 3)
        if len(parts) < 3:
            continue
        if parts[0] == "SCENARIO":
            scenarios[parts[1]] = (parts[2], parts[3] if len(parts) > 3 else "")
        elif parts[0] == "TIMING":
            try:
                timings[parts[1]] = int(parts[2])
            except ValueError:
                pass
    return scenarios, timings


def scenario_rows(run_dir: Path) -> list[dict[str, str]]:
    rows: list[dict[str, str]] = []
    for acl in ACLS:
        for combo in COMBOS:
            for family in FAMILIES:
                log = run_dir / acl / combo / f"{family}-scenario.log"
                scenarios, _ = parse_log(log)
                for name, (status, detail) in scenarios.items():
                    rows.append({
                        "acl": acl, "combo": combo, "family": family,
                        "scenario": name, "status": status, "detail": detail,
                    })
    return rows


def write_behavior(run_dir: Path, rows: list[dict[str, str]]) -> None:
    cols = ("acl", "combo", "family", "scenario", "status", "detail")
    with (run_dir / "behavior.tsv").open("w") as out:
        out.write("\t".join(cols) + "\n")
        for r in rows:
            out.write("\t".join(r[c].replace("\t", " ") for c in cols) + "\n")

    lines = ["# Rust SDK vs Go SDK curated scenario A/B"]
    for acl in ACLS:
        for family in FAMILIES:
            for combo in COMBOS:
                sel = [r for r in rows if r["acl"] == acl and r["family"] == family and r["combo"] == combo]
                if not sel:
                    continue
                p = sum(1 for r in sel if r["status"] == "PASS")
                lines.append(f"{acl}/{combo}/{family}: passed={p}/{len(sel)}")
            fails = [r for r in rows if r["acl"] == acl and r["family"] == family
                     and r["combo"] == "batata" and r["status"] != "PASS"]
            for r in fails:
                lines.append(f"  FAIL batata/{family}/{r['scenario']}: {r['detail']}")
    (run_dir / "behavior-summary.txt").write_text("\n".join(lines) + "\n")


def write_latency(run_dir: Path) -> None:
    rows: list[dict[str, str]] = []
    for acl in ACLS:
        for combo in COMBOS:
            base = run_dir / acl / combo
            _, rust_t = parse_log(base / "rust-scenario.log")
            go_s, go_t = parse_log(base / "go-scenario.log")
            rust_s, _ = parse_log(base / "rust-scenario.log")
            for name in sorted(set(rust_t) & set(go_t)):
                paired = name == "client-init" or (
                    rust_s.get(name, ("FAIL",))[0] == "PASS"
                    and go_s.get(name, ("FAIL",))[0] == "PASS"
                )
                if not paired:
                    continue
                r_ms, g_ms = rust_t[name], go_t[name]
                rows.append({
                    "acl": acl, "combo": combo, "step": name,
                    "rust_ms": str(r_ms), "go_ms": str(g_ms),
                    "delta_ms": str(r_ms - g_ms),
                })

    cols = ("acl", "combo", "step", "rust_ms", "go_ms", "delta_ms")
    with (run_dir / "latency.tsv").open("w") as out:
        out.write("\t".join(cols) + "\n")
        for r in rows:
            out.write("\t".join(r[c] for c in cols) + "\n")

    lines = ["# Paired client latency (only steps succeeding on both SDKs)"]
    for acl in ACLS:
        for combo in COMBOS:
            sel = [r for r in rows if r["acl"] == acl and r["combo"] == combo]
            if not sel:
                continue
            rust_total = sum(int(r["rust_ms"]) for r in sel)
            go_total = sum(int(r["go_ms"]) for r in sel)
            wins = sum(1 for r in sel if int(r["delta_ms"]) < 0)
            losses = sum(1 for r in sel if int(r["delta_ms"]) > 0)
            lines.append(
                f"{acl}/{combo}: paired={len(sel)} rust_total_ms={rust_total} "
                f"go_total_ms={go_total} rust_faster={wins} go_faster={losses}"
            )
            init = [r for r in sel if r["step"] == "client-init"]
            if init:
                lines.append(
                    f"  client-init: rust={init[0]['rust_ms']}ms go={init[0]['go_ms']}ms"
                )
    (run_dir / "latency-summary.txt").write_text("\n".join(lines) + "\n")


# Go's encoding/json emits zero-valued fields (null / "" / 0 / false / {} /
# zero time / Raft indexes) that Rust's skip_serializing_if omits. These are
# serialization-shape differences, not contract divergences; prune them on
# both sides so genuine semantic omissions (e.g. ACLToken.Name) stand out.
ZERO_VALUES = (None, "", 0, 0.0, False, {}, [], "<dynamic>", "<redacted>", "0001-01-01T00:00:00Z")


def semantic_prune(value):
    if isinstance(value, dict):
        return {
            k: semantic_prune(v)
            for k, v in value.items()
            if v not in ZERO_VALUES and semantic_prune(v) not in ZERO_VALUES
        }
    if isinstance(value, list):
        return [semantic_prune(v) for v in value if v not in ZERO_VALUES]
    return value


def c2s_fingerprints(capture: Path) -> dict[str, Counter[str]]:
    """Group semantically normalized C2S request payloads by exchange identity."""
    groups: dict[str, Counter[str]] = defaultdict(Counter)
    if not capture.exists():
        return groups
    decoded = [wire.decode_record(r) for r in wire.load_raw(capture)]
    for rec in decoded:
        if rec.get("direction") != "C2S":
            continue
        identity = wire.exchange_identity(rec)
        payload = semantic_prune(wire.payload_of(rec, "request", identity))
        groups[identity][wire.fingerprint(payload)] += 1
    return groups


def write_wire_client_diff(run_dir: Path) -> None:
    """Compare Go SDK C2S requests vs Rust SDK C2S requests on the same side."""
    rows: list[dict[str, str]] = []
    for acl in ACLS:
        for combo in COMBOS:
            base = run_dir / acl / combo / "captures"
            go = c2s_fingerprints(base / "go.jsonl")
            rust = c2s_fingerprints(base / "consul-http.jsonl")
            for identity in sorted(set(go) | set(rust)):
                g, r = go.get(identity, Counter()), rust.get(identity, Counter())
                for fp, count in (g - r).items():
                    rows.append({"acl": acl, "combo": combo, "exchange": identity,
                                 "verdict": "GO_ONLY", "count": str(count),
                                 "go": wire.compact(fp), "rust": ""})
                for fp, count in (r - g).items():
                    rows.append({"acl": acl, "combo": combo, "exchange": identity,
                                 "verdict": "RUST_ONLY", "count": str(count),
                                 "go": "", "rust": wire.compact(fp)})
    # Exact normalized-fingerprint overlap count per exchange
    summary: list[str] = ["# Go SDK vs Rust SDK C2S wire diff (same registry side)"]
    for acl in ACLS:
        for combo in COMBOS:
            base = run_dir / acl / combo / "captures"
            go = c2s_fingerprints(base / "go.jsonl")
            rust = c2s_fingerprints(base / "consul-http.jsonl")
            equal = sum((go.get(k, Counter()) & rust.get(k, Counter())).total()
                        for k in set(go) & set(rust))
            go_only = sum((go.get(k, Counter()) - rust.get(k, Counter())).total()
                          for k in set(go) | set(rust))
            rust_only = sum((rust.get(k, Counter()) - go.get(k, Counter())).total()
                            for k in set(go) | set(rust))
            summary.append(
                f"{acl}/{combo}: equal={equal} go_only={go_only} rust_only={rust_only}"
            )
    cols = ("acl", "combo", "exchange", "verdict", "count", "go", "rust")
    with (run_dir / "wire-client-diff.tsv").open("w") as out:
        out.write("\t".join(cols) + "\n")
        for r in rows:
            out.write("\t".join(r[c].replace("\t", " ") for c in cols) + "\n")
    (run_dir / "wire-client-summary.txt").write_text("\n".join(summary) + "\n")


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    run_dir = Path(argv[1])
    rows = scenario_rows(run_dir)
    write_behavior(run_dir, rows)
    write_latency(run_dir)
    write_wire_client_diff(run_dir)
    print("\n".join((run_dir / "behavior-summary.txt").read_text().splitlines()))
    print("\n".join((run_dir / "latency-summary.txt").read_text().splitlines()))
    print("\n".join((run_dir / "wire-client-summary.txt").read_text().splitlines()))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
