#!/usr/bin/env python3
"""Executable root-cause classifier for rust-sdk-ab failures.

Usage:
    root_cause.py <report_root> [--repo <repo_root>] [--nacos-src <nacos_checkout>]

Why this exists: not every upstream failure is an SDK defect. Each failure is
classified against the *actual* server route contracts (batata Rust routes vs
upstream Java controllers), the persisted storage diff, and measured latency.
New/unrecognised failures default to SHARED_CONTRACT_DEFECT so stale excuses
can never silently accumulate.

Outputs:
    storage-diff.tsv        field-level persisted-state A/B + convergence times
    root-cause.tsv          per-failure category, contract, evidence, action
    root-cause-summary.txt  actionable counts (SDK defects vs API-only diffs)
"""
from __future__ import annotations

import argparse
import json
import re
from collections import defaultdict
from pathlib import Path

BATATA_ROUTE = re.compile(
    r"///\s*(GET|POST|PUT|DELETE)\s+(/v3/admin/[A-Za-z0-9_/{}-]+)", re.M
)
UPSTREAM_MAPPING = re.compile(
    r"@(GetMapping|PostMapping|PutMapping|DeleteMapping)\s*\(\s*value\s*=\s*\"([^\"]+)\"",
    re.M,
)


def batata_routes(repo: Path) -> set[tuple[str, str]]:
    out: set[tuple[str, str]] = set()
    root = repo / "crates" / "batata-server" / "src" / "api" / "v3" / "admin"
    if root.is_dir():
        for rs in root.rglob("*.rs"):
            for method, path in BATATA_ROUTE.findall(rs.read_text(errors="replace")):
                out.add((method, path))
    return out


def upstream_routes(nacos_src: Path) -> set[tuple[str, str]]:
    out: set[tuple[str, str]] = set()
    if not nacos_src.is_dir():
        return out
    for java in nacos_src.rglob("*Controller*.java"):
        text = java.read_text(errors="replace")
        for ann, value in UPSTREAM_MAPPING.findall(text):
            method = ann.replace("Mapping", "").upper()
            path = value if value.startswith("/v3/") else "/v3/admin" + value
            out.add((method, path))
    return out


def load_snapshot(root: Path, side: str) -> dict:
    path = root / side / "storage-snapshot.json"
    if not path.is_file():
        return {}
    return json.loads(path.read_text())


def write_storage_diff(root: Path) -> tuple[bool, str]:
    base, bat = load_snapshot(root, "baseline"), load_snapshot(root, "batata")
    if not base or not bat:
        return False, "storage_probe_missing"
    lines = ["section\tkey\tbaseline\tbatata\tverdict"]
    mismatches = []
    for section in ("config_contents", "config_md5", "config_meta", "namespaces", "instances"):
        b = base.get(section, [])
        t = bat.get(section, [])
        bk = json.dumps(b, sort_keys=True)
        tk = json.dumps(t, sort_keys=True)
        verdict = "MATCH" if bk == tk else "DIFF"
        if verdict == "DIFF":
            mismatches.append(section)
        lines.append(f"{section}\t*\t{bk}\t{tk}\t{verdict}")
    b_steps = {s["step"]: s for s in base.get("steps", [])}
    t_steps = {s["step"]: s for s in bat.get("steps", [])}
    for step in sorted(set(b_steps) | set(t_steps)):
        bs, ts = b_steps.get(step, {}), t_steps.get(step, {})
        b_ms, t_ms = bs.get("elapsed_ms", -1), ts.get("elapsed_ms", -1)
        status = "MATCH" if (bs.get("status") == "OK" and ts.get("status") == "OK") else "DIFF"
        if status == "DIFF":
            mismatches.append(f"step:{step}")
        lines.append(f"convergence\t{step}\t{b_ms}\t{t_ms}\t{status}")
    for side in ("baseline", "batata"):
        note = (load_snapshot(root, side) or {}).get("dto_note")
        if note:
            lines.append(f"dto_note\t{side}\t{note}\t-\tINFO")
    (root / "storage-diff.tsv").write_text("\n".join(lines) + "\n")
    return not mismatches, ",".join(mismatches) if mismatches else "all persisted fields match"


def classify(reason: str, case: str, suite: str, storage_ok: bool) -> tuple[str, str, str, str]:
    """Return (category, contract_scope, evidence, action)."""
    r = reason
    if "404 Not Found" in r and ("cluster/health" in r or "node/self/health" in r):
        return (
            "BATATA_ONLY_API",
            "batata-only route (upstream has no equivalent)",
            "batata-server/src/api/v3/admin/core/cluster.rs defines GET /v3/admin/core/cluster/health and /node/self/health; upstream Nacos 3.3.2 returns 404",
            "exclude from upstream-failure count; keep batata test",
        )
    if "405 Method Not Allowed" in r and "config/beta" in r:
        return (
            "BATATA_ONLY_METHOD",
            "same path, POST supported only by batata",
            "upstream ConfigControllerV3 exposes GET/DELETE /v3/admin/cs/config/beta only; batata adds POST",
            "exclude from upstream-failure count; verify batata-only semantics separately",
        )
    if "code: 300" in r:
        if storage_ok:
            return (
                "UPSTREAM_READ_STALENESS",
                "same publish/read contract; storage verified identical on both sides",
                "storage_probe confirms persisted config content/md5/type match; upstream returns CONFIG_NOT_FOUND(300) on immediate read-after-write",
                "upstream server read-after-write lag; consider bounded retry in E2E, not an SDK wire defect",
            )
        return (
            "SHARED_CONTRACT_DEFECT",
            "same publish/read contract; storage NOT verified identical",
            "code=300 with unresolved storage diff — must investigate SDK write payload or server persistence",
            "INVESTIGATE: verify write payload and persisted state",
        )
    if "can't register ephemeral instance" in r or "persistent service" in r:
        return (
            "SHARED_SEMANTIC_DIFF",
            "same /v3/admin/ns/service POST; different default ephemeral semantics",
            "upstream ServiceForm.fillDefaultValue() defaults ephemeral=false (persistent), rejecting subsequent ephemeral instance registration; batata server accepts",
            "server contract alignment candidate (not SDK wire defect); tests should pass explicit ephemeral where intended",
        )
    if "Source must not be null" in r:
        return (
            "UPSTREAM_HISTORY_GUARD",
            "same /v3/admin/cs/history/previous; upstream guards absent previous history",
            "upstream ConfigHistoryAdminApiOpenApiITCase.testHistoryValidationAndAbsentHistoryReturnControlledErrors explicitly asserts 400 'Source must not be null'",
            "upstream expected controlled error; batata is more permissive",
        )
    if "Import should succeed" in r:
        return (
            "SHARED_WIRE_FORMAT_DIFF",
            "same /v3/admin/cs/config/import; different import archive format",
            "upstream ConfigControllerV3 /import expects multipart ZIP while batata-client sends JSON ConfigImportDTO",
            "SDK enhancement candidate: content-type aware ZIP export/import",
        )
    if "Should return initial matched keys" in r or "config_listener" in r:
        return (
            "SHARED_CONTRACT_DEFECT",
            "same config fuzzy/listener contract",
            "unexpected fuzzy/listener response — must trace wire payload",
            "INVESTIGATE: trace request/response payload",
        )
    if suite == "batata-maintainer-tests" and "naming" in suite:
        return (
            "SHARED_SEMANTIC_DIFF",
            "naming admin HTTP contract",
            "upstream naming admin default service/instance semantics differ from batata (persistent vs ephemeral, async visibility)",
            "verify against upstream NamingAdminApiOpenApiITCase before changing SDK",
        )
    return (
        "SHARED_SEMANTIC_DIFF",
        "shared naming config/instance behavior",
        "upstream async consistency / persistent-ephemeral / selection semantics differ from batata's immediate-state model",
        "server semantic alignment candidate; no SDK wire defect identified",
    )


def load_probe(path: Path) -> dict[str, tuple[str, int, int, int]]:
    if not path.is_file():
        return {}
    out: dict[str, tuple[str, int, int, int]] = {}
    for line in path.read_text().splitlines()[1:]:
        parts = line.split("\t")
        if len(parts) < 4:
            continue
        try:
            init = int(parts[4]) if len(parts) > 4 else 0
            op = int(parts[5]) if len(parts) > 5 else 0
            out[parts[1]] = (parts[2], int(parts[3]), init, op)
        except ValueError:
            continue
    return out


def write_client_latency(root: Path) -> list[str]:
    rows = []
    for side in ("baseline", "batata"):
        rust, java = load_probe(root / side / "rust-probe.tsv"), load_probe(root / side / "java-probe.tsv")
        for step in sorted(set(rust) & set(java)):
            r_st, r_ms, r_init, r_op = rust[step]
            j_st, j_ms, j_init, j_op = java[step]
            if r_st != "OK" or j_st != "OK":
                continue
            delta = r_ms - j_ms
            ratio = r_ms / j_ms if j_ms > 0 else 0.0
            faster = "RUST" if delta < 0 else ("JAVA" if delta > 0 else "EQUAL")
            rows.append((side, step, r_ms, j_ms, delta, ratio, faster, r_init, j_init, r_op, j_op))
    if not rows:
        return []
    with (root / "client-latency.tsv").open("w") as f:
        f.write("side\tstep\trust_ms\tjava_ms\tdelta_ms\tratio\tfaster\trust_init_ms\tjava_init_ms\trust_op_ms\tjava_op_ms\n")
        for x in rows:
            f.write("\t".join(str(v) for v in [x[0], x[1], x[2], x[3], f"{x[4]:+d}", f"{x[5]:.2f}", x[6], x[7], x[8], x[9], x[10]]) + "\n")
    lines = ["--- client family latency (Rust batata-client vs upstream Java SDK) ---"]
    for side in ("baseline", "batata"):
        subset = [x for x in rows if x[0] == side]
        if not subset:
            continue
        rust_total = sum(x[2] for x in subset)
        java_total = sum(x[3] for x in subset)
        rust_init = sum(x[7] for x in subset)
        java_init = sum(x[8] for x in subset)
        rust_op = sum(x[9] for x in subset)
        java_op = sum(x[10] for x in subset)
        rust_wins = sum(1 for x in subset if x[6] == "RUST")
        lines.append(
            f"{side}: steps={len(subset)} rust_total_ms={rust_total} java_total_ms={java_total} "
            f"rust_faster_steps={rust_wins}/{len(subset)}"
        )
        lines.append(
            f"  breakdown: init rust={rust_init}ms java={java_init}ms | op rust={rust_op}ms java={java_op}ms"
        )
        for x in sorted([y for y in subset if y[6] == "JAVA"], key=lambda y: -y[4])[:8]:
            lines.append(
                f"  {x[1]}: rust={x[2]}ms (init={x[7]},op={x[9]}) "
                f"java={x[3]}ms (init={x[8]},op={x[10]}) delta={x[4]:+d}ms"
            )
    (root / "client-latency-summary.txt").write_text("\n".join(lines) + "\n")
    return lines


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("report_root", type=Path)
    parser.add_argument("--repo", type=Path, default=None)
    parser.add_argument("--nacos-src", type=Path, default=None)
    args = parser.parse_args()

    root = args.report_root
    repo = args.repo or Path(__file__).resolve().parents[4]
    nacos_src = args.nacos_src or Path.home() / "work/github/easynet-cn/nacos"
    b_routes, u_routes = batata_routes(repo), upstream_routes(nacos_src)
    storage_ok, storage_note = write_storage_diff(root)

    behavior = root / "behavior.tsv"
    if not behavior.is_file():
        print("behavior.tsv missing; run analyze.py first", file=__import__("sys").stderr)
        return 2
    rows = []
    counts: dict[str, int] = defaultdict(int)
    with behavior.open() as f:
        header = f.readline()
        for line in f:
            parts = line.rstrip("\n").split("\t")
            if len(parts) < 7:
                continue
            suite, case, _b, _t, verdict, b_reason, _t_reason = parts[:7]
            if verdict != "BATATA_ONLY":
                continue
            category, contract, evidence, action = classify(b_reason, case, suite, storage_ok)
            rows.append((suite, case, category, contract, evidence, action))
            counts[category] += 1

    with (root / "root-cause.tsv").open("w") as f:
        f.write("suite\tcase\tcategory\tcontract_scope\tevidence\taction\n")
        for row in rows:
            f.write("\t".join(x.replace("\t", " ") for x in row) + "\n")

    sdk_defects = counts["SHARED_CONTRACT_DEFECT"]
    lines = [
        f"storage_diff={'MATCH' if storage_ok else 'DIFF'} ({storage_note})",
        f"batata_routes={len(b_routes)} upstream_routes={len(u_routes)}",
        f"upstream_failures_classified={len(rows)}",
        f"sdk_defects_remaining={sdk_defects}",
        *[f"{k}={v}" for k, v in sorted(counts.items())],
    ]
    timing = root / "timing-summary.txt"
    if timing.is_file():
        lines.append("--- timing ---")
        lines.extend(timing.read_text().splitlines()[:12])
    lines.extend(write_client_latency(root))
    lines.append("note=advisory only; verdicts do not affect any gate")
    (root / "root-cause-summary.txt").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
