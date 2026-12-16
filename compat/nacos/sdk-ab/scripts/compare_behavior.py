#!/usr/bin/env python3
"""Compare per-case PASS/FAIL between baseline and batata sdk-tests runs.

Reads collected suite results:
    <run>/<lang>/<combo>/results/TEST-*.xml     (Java Surefire XML)
    <run>/<lang>/<combo>/results/go-test.jsonl  (go test -json)
and writes under <run>/<lang>/:
    behavior-diff.tsv       one row per case: baseline vs batata verdict
    behavior-summary.txt    counts + the shared/only classification

Verdicts:
    BOTH_PASS    both sides passed (expected for shared semantics)
    BOTH_FAIL    both sides failed (shared failure, e.g. SDK-side bug)
    BOTH_SKIP    both sides skipped/disabled
    BASE_ONLY    case ran/passed only on upstream
    COMBO_ONLY   case ran/passed only on batata
    REGRESSION   baseline passed, batata failed  <-- the signal we care about
    GAIN         baseline failed, batata passed

Advisory/report-only: never fails a gate; exit code is always 0.
"""
from __future__ import annotations

import json
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

SKIP_STATES = {"skipped", "disabled", "skip"}


def read_java(result_dir: Path) -> dict[str, str]:
    cases: dict[str, str] = {}
    for xml in sorted(result_dir.glob("TEST-*.xml")):
        try:
            root = ET.parse(xml).getroot()
        except ET.ParseError:
            continue
        cls = root.attrib.get("name") or xml.stem[5:]
        for tc in root.findall("testcase"):
            name = tc.attrib.get("name", "")
            key = f"{cls}::{name}"
            if tc.find("failure") is not None or tc.find("error") is not None:
                cases[key] = "fail"
            elif tc.find("skipped") is not None:
                cases[key] = "skip"
            else:
                cases[key] = "pass"
    return cases


def read_go(result_dir: Path) -> dict[str, str]:
    """go test -json: last Action per Test wins; build failures are 'fail'."""
    cases: dict[str, str] = {}
    src = result_dir / "go-test.jsonl"
    if not src.exists():
        return cases
    for line in src.read_text(errors="replace").splitlines():
        if not line.strip():
            continue
        try:
            rec = json.loads(line)
        except json.JSONDecodeError:
            continue
        test = rec.get("Test")
        action = rec.get("Action")
        if not test or not action:
            continue
        if action in ("pass", "fail", "skip"):
            cases[test] = "skip" if action in SKIP_STATES else action
    return cases


def state(cases: dict[str, str], key: str) -> str:
    return cases.get(key, "absent")


def verdict(b: str, c: str) -> str:
    pair = (b, c)
    table = {
        ("pass", "pass"): "BOTH_PASS",
        ("fail", "fail"): "BOTH_FAIL",
        ("skip", "skip"): "BOTH_SKIP",
        ("pass", "absent"): "BASE_ONLY",
        ("absent", "pass"): "COMBO_ONLY",
        ("pass", "fail"): "REGRESSION",
        ("fail", "pass"): "GAIN",
        ("fail", "absent"): "BASE_ONLY",
        ("absent", "fail"): "COMBO_ONLY",
        ("skip", "absent"): "BASE_ONLY",
        ("absent", "skip"): "COMBO_ONLY",
        ("pass", "skip"): "BASE_ONLY",
        ("skip", "pass"): "COMBO_ONLY",
        ("fail", "skip"): "BOTH_FAIL",
        ("skip", "fail"): "BOTH_FAIL",
        ("absent", "absent"): "BOTH_SKIP",
    }
    return table.get(pair, "REVIEW")


def compare(run_dir: Path, lang: str) -> dict[str, int]:
    base_dir = run_dir / lang / "baseline" / "results"
    combo_dir = run_dir / lang / "batata" / "results"
    reader = read_java if lang == "java" else read_go
    base, combo = reader(base_dir), reader(combo_dir)

    counts = {k: 0 for k in ("BOTH_PASS", "BOTH_FAIL", "BOTH_SKIP", "BASE_ONLY",
                             "COMBO_ONLY", "REGRESSION", "GAIN", "REVIEW")}
    rows: list[str] = ["case\tbaseline\tbatata\tverdict"]
    for key in sorted(set(base) | set(combo)):
        b, c = state(base, key), state(combo, key)
        v = verdict(b, c)
        counts[v] += 1
        rows.append(f"{key}\t{b}\t{c}\t{v}")

    (run_dir / lang).mkdir(parents=True, exist_ok=True)
    (run_dir / lang / "behavior-diff.tsv").write_text("\n".join(rows) + "\n")
    summary = (
        f"lang={lang}\n"
        f"baseline_cases={len(base)}\n"
        f"batata_cases={len(combo)}\n"
        + "\n".join(f"{k}={v}" for k, v in counts.items())
        + "\nNOTE: REGRESSION (baseline pass / batata fail) is the actionable signal; "
        "BASE_ONLY/COMBO_ONLY include suite-shape differences and batata-specific "
        "cases that need manual triage before being called defects.\n"
    )
    (run_dir / lang / "behavior-summary.txt").write_text(summary)
    return counts


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    run_dir = Path(argv[1])
    all_counts: dict[str, int] = {}
    for lang in ("java", "go"):
        if not (run_dir / lang / "baseline" / "results").exists():
            print(f"warn: missing {lang}/baseline/results", file=sys.stderr)
            continue
        c = compare(run_dir, lang)
        for k, v in c.items():
            all_counts[k] = all_counts.get(k, 0) + v
        print(f"[{lang}] " + " ".join(f"{k}={v}" for k, v in c.items()))
    print("[total] " + " ".join(f"{k}={v}" for k, v in sorted(all_counts.items())))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
