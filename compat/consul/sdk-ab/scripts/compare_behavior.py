#!/usr/bin/env python3
"""Compare per-case PASS/FAIL between baseline and batata consul-go-tests runs.

Reads collected suite results:
    <run>/<acl>/<combo>/results/go-test.jsonl
and writes under <run>/<acl>/:
    behavior-diff.tsv       one row per case: baseline vs batata verdict
    behavior-summary.txt    counts + classification

Verdicts (same vocabulary as compat/nacos/sdk-ab):
    BOTH_PASS    both sides passed
    BOTH_FAIL    both sides failed (shared failure, e.g. upstream-only feature)
    BOTH_SKIP    both sides skipped/disabled
    BASE_ONLY    case ran/passed only on upstream Consul
    COMBO_ONLY   case ran/passed only on batata
    REGRESSION   baseline passed, batata failed  <-- the actionable signal
    GAIN         baseline failed, batata passed

Advisory/report-only: never fails a gate; exit code is always 0.
"""
from __future__ import annotations

import sys
from pathlib import Path

# Phase 3: protocol-agnostic verdict/parsing logic lives in compat/_shared/.
# The Nacos harness keeps its own copy to preserve its evidence chain.
sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "_shared"))
from behavior_verdict import ALL_VERDICTS, go_cases, verdict  # noqa: E402


def read_go(result_dir: Path) -> dict[str, str]:
    src = result_dir / "go-test.jsonl"
    return go_cases(src.read_text(errors="replace")) if src.exists() else {}


def state(cases: dict[str, str], key: str) -> str:
    return cases.get(key, "absent")


def compare(run_dir: Path, acl: str) -> dict[str, int]:
    base = read_go(run_dir / acl / "baseline" / "results")
    combo = read_go(run_dir / acl / "batata" / "results")
    counts = {k: 0 for k in ALL_VERDICTS}
    rows = ["case\tbaseline\tbatata\tverdict"]
    for key in sorted(set(base) | set(combo)):
        b, c = state(base, key), state(combo, key)
        v = verdict(b, c)
        counts[v] += 1
        rows.append(f"{key}\t{b}\t{c}\t{v}")

    out = run_dir / acl
    out.mkdir(parents=True, exist_ok=True)
    (out / "behavior-diff.tsv").write_text("\n".join(rows) + "\n")
    (out / "behavior-summary.txt").write_text(
        f"acl={acl}\n"
        f"baseline_cases={len(base)}\n"
        f"batata_cases={len(combo)}\n"
        + "\n".join(f"{k}={v}" for k, v in counts.items())
        + "\nNOTE: REGRESSION (baseline pass / batata fail) is the actionable signal; "
        "BASE_ONLY/COMBO_ONLY include suite-shape differences and need manual triage "
        "before being called defects.\n"
    )
    return counts


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    run_dir = Path(argv[1])
    totals: dict[str, int] = {}
    for acl in ("acl-off", "acl-on"):
        if not (run_dir / acl / "baseline" / "results").exists():
            print(f"warn: missing {acl}/baseline/results", file=sys.stderr)
            continue
        counts = compare(run_dir, acl)
        for k, v in counts.items():
            totals[k] = totals.get(k, 0) + v
        print(f"[{acl}] " + " ".join(f"{k}={v}" for k, v in counts.items()))
    print("[total] " + " ".join(f"{k}={v}" for k, v in sorted(totals.items())))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
