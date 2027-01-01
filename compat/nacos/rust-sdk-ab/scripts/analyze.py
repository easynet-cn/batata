#!/usr/bin/env python3
"""Offline analyzer for rust-sdk-ab behavior A/B.

Usage:
    analyze.py <report_root>

Reads per-side Rust test logs at <report_root>/<side>/<suite>/<binary>.log and
emits:
    behavior.tsv          per-case baseline vs batata verdict
    upstream-failures.tsv cases that failed against upstream Nacos (SDK defects
                          or upstream/batata topology differences, to triage)
    summary.txt           counts and headline verdicts

Advisory/report-only: never affects a gate.
"""
from __future__ import annotations

import re
import sys
from collections import defaultdict
from pathlib import Path

CASE = re.compile(r"^test (\S+) \.\.\. (ok|FAILED|ignored)", re.M)
PANIC_THREAD = re.compile(
    r"^thread '([^']+)'(?: \(\d+\))? panicked at ([^\n]+)\n([^\n]+)", re.M
)
PANIC = re.compile(r"panicked at ([^\n]+)|Error: ([^\n]+)|assertion[^\n]+", re.I)
FAIL_HEADER = re.compile(r"^---- (\S+) stdout ----$", re.M)


def parse_log(path: Path, side: str, suite: str) -> tuple[dict[str, str], dict[str, str]]:
    text = path.read_text(errors="replace")
    cases = {m.group(1): m.group(2).upper() for m in CASE.finditer(text)}
    # Normalise OK -> PASS and IGNORED -> SKIP.
    cases = {k: {"OK": "PASS", "FAILED": "FAIL", "IGNORED": "SKIP"}[v] for k, v in cases.items()}

    reasons: dict[str, str] = {}
    # With --nocapture, libtest prints panic lines directly rather than inside
    # `---- <name> stdout ----` sections.
    for m in PANIC_THREAD.finditer(text):
        reasons[m.group(1)] = " ".join(f"{m.group(2)} {m.group(3)}".split())[:300]
    sections = list(FAIL_HEADER.finditer(text))
    for idx, hdr in enumerate(sections):
        name = hdr.group(1)
        if name in reasons:
            continue
        end = sections[idx + 1].start() if idx + 1 < len(sections) else len(text)
        body = text[hdr.end() : end]
        pm = PANIC.search(body)
        if pm:
            reason = (pm.group(1) or pm.group(2) or pm.group(0)).strip()
            reasons[name] = " ".join(reason.split())[:300]
        else:
            reasons[name] = "FAIL (no panic line captured)"
    return cases, reasons


def collect(root: Path, side: str) -> tuple[dict[tuple[str, str], str], dict[tuple[str, str], str]]:
    results: dict[tuple[str, str], str] = {}
    reasons: dict[tuple[str, str], str] = {}
    side_dir = root / side
    if not side_dir.is_dir():
        return results, reasons
    for log in sorted(side_dir.rglob("*.log")):
        suite = log.parent.name
        cases, fail_reasons = parse_log(log, side, suite)
        for name, verdict in cases.items():
            key = (suite, name)
            results[key] = verdict
        for name, reason in fail_reasons.items():
            reasons[(suite, name)] = reason
    return results, reasons


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    root = Path(argv[1])
    base, base_reasons = collect(root, "baseline")
    bat, bat_reasons = collect(root, "batata")
    keys = sorted(set(base) | set(bat))

    verdicts: dict[tuple[str, str], str] = {}
    counts: dict[str, int] = defaultdict(int)
    for key in keys:
        b = base.get(key, "MISSING")
        t = bat.get(key, "MISSING")
        if b == "PASS" and t == "PASS":
            v = "BOTH_PASS"
        elif b == "PASS" and t == "FAIL":
            v = "UPSTREAM_ONLY"
        elif b == "FAIL" and t == "PASS":
            v = "BATATA_ONLY"
        elif b == "FAIL" and t == "FAIL":
            v = "BOTH_FAIL"
        else:
            v = "MISSING_OR_SKIP"
        verdicts[key] = v
        counts[v] += 1

    with (root / "behavior.tsv").open("w") as f:
        f.write("suite\tcase\tbaseline\tbatata\tverdict\tbaseline_reason\tbatata_reason\n")
        for key in keys:
            suite, name = key
            f.write(
                f"{suite}\t{name}\t{base.get(key, 'MISSING')}\t{bat.get(key, 'MISSING')}\t"
                f"{verdicts[key]}\t{base_reasons.get(key, '').replace(chr(9), ' ')}\t"
                f"{bat_reasons.get(key, '').replace(chr(9), ' ')}\n"
            )

    upstream_fail = [k for k in keys if base.get(k) == "FAIL"]
    with (root / "upstream-failures.tsv").open("w") as f:
        f.write("suite\tcase\tbaseline\tbatata\tverdict\tbaseline_reason\n")
        for key in upstream_fail:
            suite, name = key
            f.write(
                f"{suite}\t{name}\t{base.get(key)}\t{bat.get(key, 'MISSING')}\t"
                f"{verdicts[key]}\t{base_reasons.get(key, '').replace(chr(9), ' ')}\n"
            )

    lines = [
        f"baseline_cases={len(base)}",
        f"batata_cases={len(bat)}",
        f"total_cases={len(keys)}",
        f"upstream_fail={len(upstream_fail)}",
        *[f"{k}={counts[k]}" for k in sorted(counts)],
        "note=advisory only; verdicts do not affect any gate",
    ]
    (root / "summary.txt").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
