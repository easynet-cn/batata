#!/usr/bin/env python3
"""Verify upstream-anchored golden regression tests for comparison-discovered defects.

Every defect found by an A/B comparison and fixed in a commit must leave behind
an executable test in the repository. This checker validates the test exists,
the named fix commit is an ancestor of HEAD, and no entry is stale.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MAP_FILE = Path(__file__).resolve().parent / "golden_regressions.json"


def check_entries(root: Path, entries: list[dict], verify_git: bool = True) -> list[str]:
    problems: list[str] = []
    seen: set[str] = set()
    for e in entries:
        eid = e.get("id", "<unnamed>")
        if eid in seen:
            problems.append(f"{eid}: duplicate id")
        seen.add(eid)
        rel = e.get("file", "")
        path = root / rel
        if not path.is_file():
            problems.append(f"{eid}: test file {rel!r} missing")
            continue
        test = e.get("test", "")
        if not test or f"fn {test}" not in path.read_text(errors="replace"):
            problems.append(f"{eid}: test {test!r} not found in {rel}")
        commit = e.get("fix_commit", "")
        if not commit or len(commit) < 7:
            problems.append(f"{eid}: invalid fix_commit {commit!r}")
        elif verify_git:
            r = subprocess.run(["git", "merge-base", "--is-ancestor", commit, "HEAD"],
                               cwd=root, capture_output=True)
            if r.returncode != 0:
                problems.append(f"{eid}: fix_commit {commit!r} is not an ancestor of HEAD")
        if len(e.get("discovered_by", "")) < 10 or len(e.get("defect", "")) < 10:
            problems.append(f"{eid}: defect and discovered_by must be documented")
    return problems


def self_test() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        path = root / "crates/example/tests/wire.rs"
        path.parent.mkdir(parents=True)
        path.write_text("#[test] fn golden_case() {}\n")
        good = [{"id": "x", "defect": "missing upstream field",
                 "discovered_by": "compat/example A/B run", "fix_commit": "abcdef1",
                 "file": "crates/example/tests/wire.rs", "test": "golden_case"}]
        assert not check_entries(root, good, verify_git=False)
        bad = json.loads(json.dumps(good))
        bad[0]["test"] = "nonexistent_case"
        assert any("not found" in p for p in check_entries(root, bad, verify_git=False))
        bad = json.loads(json.dumps(good))
        bad[0]["file"] = "crates/missing.rs"
        assert any("missing" in p for p in check_entries(root, bad, verify_git=False))
    print("SELF-TEST PASS: golden regression inventory")
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--root", type=Path, default=ROOT)
    ap.add_argument("--map", type=Path, default=MAP_FILE)
    args = ap.parse_args(argv)
    if args.self_test:
        return self_test()
    if not args.check:
        ap.print_help()
        return 2
    data = json.loads(args.map.read_text())
    if data.get("schema") != 1:
        print("BLOCKER: golden_regressions schema must be 1")
        return 1
    problems = check_entries(args.root, data["entries"])
    if problems:
        for p in problems:
            print(f"BLOCKER: {p}")
        print("GOLDEN REGRESSION CHECK FAILED")
        return 1
    print(f"GOLDEN REGRESSION CHECK OK ({len(data['entries'])} anchored tests)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
