#!/usr/bin/env python3
"""Build a per-case behaviour A/B table from two Apollo Maven Surefire runs.

Usage:
    compare_behavior.py <run-dir>

<run-dir> layout (produced by run_ab.sh):
    <profile>/baseline/results/surefire/TEST-*.xml
    <profile>/batata/results/surefire/TEST-*.xml

Case names are Maven `class#method` ids. Verdicts come from the canonical
compat/_shared/behavior_verdict.py table so Apollo uses the same vocabulary
as Consul. Output: behavior-diff.tsv + behavior-summary.txt per profile, and
an aggregate summary.txt.
"""
from __future__ import annotations

import sys
import xml.etree.ElementTree as ET
from collections import Counter
from pathlib import Path

SHARED = Path(__file__).resolve().parents[3] / "_shared"
sys.path.insert(0, str(SHARED))
from behavior_verdict import ALL_VERDICTS, verdict  # noqa: E402


def surefire_cases(result_dir: Path) -> dict[str, str]:
    cases: dict[str, str] = {}
    for xml in sorted(result_dir.glob("TEST-*.xml")):
        try:
            root = ET.parse(xml).getroot()
        except ET.ParseError:
            continue
        cls = root.get("name", xml.stem.removeprefix("TEST-"))
        for tc in root.iter("testcase"):
            name = tc.get("name", "")
            case = f"{cls}#{name}"
            if tc.find("skipped") is not None:
                state = "skip"
            elif tc.find("failure") is not None or tc.find("error") is not None:
                state = "fail"
            else:
                state = "pass"
            cases[case] = state
    return cases


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    run_dir = Path(argv[1])
    totals: Counter[str] = Counter()
    lines = ["run=" + run_dir.name, "note=advisory only; verdicts do not affect any gate", "--- behaviour"]
    for profile in ("auth-off",):
        base = surefire_cases(run_dir / profile / "baseline" / "results" / "surefire")
        combo = surefire_cases(run_dir / profile / "batata" / "results" / "surefire")
        counts: Counter[str] = Counter()
        out = run_dir / profile
        out.mkdir(parents=True, exist_ok=True)
        with (out / "behavior-diff.tsv").open("w") as f:
            f.write("case\tbaseline\tbatata\tverdict\n")
            for case in sorted(set(base) | set(combo)):
                b, c = base.get(case, "absent"), combo.get(case, "absent")
                v = verdict(b, c)
                counts[v] += 1
                totals[v] += 1
                f.write(f"{case}\t{b}\t{c}\t{v}\n")
        with (out / "behavior-summary.txt").open("w") as f:
            f.write(f"profile={profile} baseline_cases={len(base)} combo_cases={len(combo)}\n")
            for v in ALL_VERDICTS:
                f.write(f"{v}={counts[v]}\n")
        parts = " ".join(f"{v}={counts[v]}" for v in ALL_VERDICTS)
        lines.append(f"[{profile}] {parts}")
    lines.append("[total] " + " ".join(f"{v}={totals[v]}" for v in ALL_VERDICTS))
    # run_ab.sh redirects this output into summary.txt after writing image and
    # per-side rc lines there. Do not overwrite it from inside the comparator.
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
