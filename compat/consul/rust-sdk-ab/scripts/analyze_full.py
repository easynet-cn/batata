#!/usr/bin/env python3
"""Per-case behaviour A/B for the full 129-case Rust Consul SDK suite.

Usage: analyze_full.py <report_root>
Reads <root>/{baseline,batata}/suite.log produced by `cargo test` and emits
behavior.tsv plus a summary using the shared verdict table. Advisory only.
"""
from __future__ import annotations

import re
import sys
import tempfile
from collections import Counter
from pathlib import Path

SCRIPTS = Path(__file__).resolve().parents[3] / "_shared"
sys.path.insert(0, str(SCRIPTS))
import behavior_verdict as bv  # noqa: E402

CASE_RE = re.compile(r"^test\s+(\S+)\s+\.\.\.\s+(ok|FAILED|ignored)\s*$")


def parse_suite(text: str) -> dict[str, str]:
    """Last status per test name wins (cargo test may print retries)."""
    cases: dict[str, str] = {}
    for line in text.splitlines():
        m = CASE_RE.match(line.strip())
        if m:
            status = m.group(2)
            cases[m.group(1)] = {"ok": "pass", "FAILED": "fail", "ignored": "skip"}[status]
    return cases


def analyze(root: Path) -> tuple[int, list[str]]:
    base = parse_suite((root / "baseline/suite.log").read_text(errors="replace"))
    combo = parse_suite((root / "batata/suite.log").read_text(errors="replace"))
    names = sorted(set(base) | set(combo))
    counts: Counter[str] = Counter()
    lines = ["case\tbaseline\tcombo\tverdict"]
    for name in names:
        b, c = base.get(name, "absent"), combo.get(name, "absent")
        v = bv.verdict(b, c)
        counts[v] += 1
        lines.append(f"{name}\t{b}\t{c}\t{v}")
    (root / "behavior.tsv").write_text("\n".join(lines) + "\n")
    out = [f"cases={len(names)}",
           *[f"{k}={counts[k]}" for k in bv.ALL_VERDICTS]]
    return len(names), out


def self_test() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "baseline").mkdir()
        (root / "batata").mkdir()
        (root / "baseline/suite.log").write_text("test a ... ok\ntest b ... ok\n")
        (root / "batata/suite.log").write_text("test a ... ok\ntest b ... FAILED\n")
        n, lines = analyze(root)
        assert n == 2 and "BOTH_PASS=1" in lines and "REGRESSION=1" in lines, lines
    print("SELF-TEST PASS: full-suite behaviour A/B")
    return 0


def main(argv: list[str]) -> int:
    if argv == ["--self-test"]:
        return self_test()
    if len(argv) != 1:
        print(__doc__, file=sys.stderr)
        return 2
    _, lines = analyze(Path(argv[0]))
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
