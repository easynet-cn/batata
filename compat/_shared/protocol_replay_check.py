#!/usr/bin/env python3
"""Fail-closed upstream-replay coverage map for non-SDK protocol suites.

The two protocol/wire suites assert raw wire contracts that no official SDK
public API can express. Each test source file must declare either an upstream
replay harness that exercises the same contract, or an explicit
NO_UPSTREAM_EQUIVALENT rationale. New protocol files without a declaration
block `stage_check`, so they cannot silently drift out of upstream validation.
"""
from __future__ import annotations

import argparse
import json
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MAP_FILE = Path(__file__).resolve().parent / "protocol-replay.json"
VALID_STATUS = {"UPSTREAM_REPLAY", "NO_UPSTREAM_EQUIVALENT"}
SUITE_GLOBS = (
    "sdk-tests/java-protocol-tests/src/test/java/io/batata/tests/*Test.java",
    "sdk-tests/consul-protocol-tests/*_test.go",
)


def protocol_files(root: Path) -> set[str]:
    found: set[str] = set()
    for pattern in SUITE_GLOBS:
        for path in sorted(root.glob(pattern)):
            text = path.read_text(errors="replace")
            if "func Test" in text or "@Test" in text:
                found.add(path.relative_to(root).as_posix())
    return found


def validate(root: Path, data: dict) -> list[str]:
    problems: list[str] = []
    if data.get("schema") != 1:
        problems.append("protocol-replay schema must be 1")
    entries = data.get("entries", [])
    seen: set[str] = set()
    for entry in entries:
        rel = entry.get("file", "")
        if rel in seen:
            problems.append(f"{rel}: duplicate entry")
        seen.add(rel)
        status = entry.get("status")
        if status not in VALID_STATUS:
            problems.append(f"{rel}: invalid status {status!r}")
        rationale = entry.get("rationale", "")
        if not isinstance(rationale, str) or len(rationale.strip()) < 20:
            problems.append(f"{rel}: rationale must be at least 20 characters")
        if status == "UPSTREAM_REPLAY":
            harness = entry.get("harness", "")
            if not (root / harness).is_dir():
                problems.append(f"{rel}: harness {harness!r} does not exist")
        elif entry.get("harness"):
            problems.append(f"{rel}: NO_UPSTREAM_EQUIVALENT must not name a harness")
    for missing in sorted(protocol_files(root) - seen):
        problems.append(f"UNDECLARED protocol test file: {missing}")
    for stale in sorted(seen - protocol_files(root)):
        problems.append(f"STALE replay entry (file missing): {stale}")
    return problems


def self_test() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "sdk-tests/java-protocol-tests/src/test/java/io/batata/tests").mkdir(parents=True)
        (root / "sdk-tests/consul-protocol-tests").mkdir(parents=True)
        (root / "compat/nacos/sdk-diff").mkdir(parents=True)
        (root / "sdk-tests/java-protocol-tests/src/test/java/io/batata/tests/FooTest.java").write_text("@Test void foo() {}")
        good = {"schema": 1, "entries": [
            {"file": "sdk-tests/java-protocol-tests/src/test/java/io/batata/tests/FooTest.java",
             "status": "UPSTREAM_REPLAY", "harness": "compat/nacos/sdk-diff",
             "rationale": "Replayed against upstream Nacos 3.3.2 through the recording proxy."}
        ]}
        assert not validate(root, good), validate(root, good)
        (root / "sdk-tests/consul-protocol-tests/bar_test.go").write_text("func TestBar(t *testing.T) {}")
        assert any("UNDECLARED" in p for p in validate(root, good))
        bad = json.loads(json.dumps(good))
        bad["entries"][0]["harness"] = "compat/missing"
        assert any("does not exist" in p for p in validate(root, bad))
    print("SELF-TEST PASS: protocol upstream replay map")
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
    problems = validate(args.root, json.loads(args.map.read_text()))
    if problems:
        for p in problems:
            print(f"BLOCKER: {p}")
        print("PROTOCOL REPLAY MAP FAILED")
        return 1
    print(f"PROTOCOL REPLAY MAP OK ({len(json.loads(args.map.read_text())['entries'])} files)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
