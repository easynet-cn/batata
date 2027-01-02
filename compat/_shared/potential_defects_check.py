#!/usr/bin/env python3
"""Validate the tracked non-binary potential-defect ledger.

Advisory A/B reports contain signals that are neither pass/fail nor pure
defects: push counts, restart consistency, client latency, upstream read
staleness, entity-only projections. Each such observation must be registered
with an upstream pin, an existing evidence artifact and an explicit status, so
it is neither lost nor silently promoted to a defect.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
MAP_FILE = Path(__file__).resolve().parent / "potential_defects.json"
VALID_STATUS = {"OPEN", "FIXED", "MITIGATED", "ACCEPTED",
                "UPSTREAM_BEHAVIOR", "KNOWN_SERVER_DIFF"}


def check_entries(root: Path, entries: list[dict], verify_git: bool = True) -> list[str]:
    problems: list[str] = []
    seen: set[str] = set()
    for e in entries:
        eid = e.get("id", "<unnamed>")
        if eid in seen:
            problems.append(f"{eid}: duplicate id")
        seen.add(eid)
        if e.get("status") not in VALID_STATUS:
            problems.append(f"{eid}: invalid status {e.get('status')!r}")
        evidence = e.get("evidence", "")
        if not evidence or not (root / evidence).is_file():
            problems.append(f"{eid}: evidence {evidence!r} does not exist")
        if not isinstance(e.get("upstream_pin"), str):
            problems.append(f"{eid}: upstream_pin required")
        if len(e.get("rationale", "").strip()) < 20:
            problems.append(f"{eid}: rationale must be at least 20 characters")
        if e.get("status") == "FIXED":
            commit = e.get("fix_commit", "")
            if verify_git and subprocess.run(
                ["git", "merge-base", "--is-ancestor", commit, "HEAD"],
                cwd=root, capture_output=True,
            ).returncode != 0:
                problems.append(f"{eid}: FIXED requires valid ancestor fix_commit")
    return problems


def emit_tsv(entries: list[dict], out: Path) -> None:
    cols = ("id", "status", "upstream_pin", "evidence", "rationale")
    lines = ["\t".join(cols)]
    for e in entries:
        lines.append("\t".join(str(e.get(c, "")).replace("\t", " ") for c in cols))
    out.write_text("\n".join(lines) + "\n")


def self_test() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        ev = root / "reports/evidence.txt"
        ev.parent.mkdir(parents=True)
        ev.write_text("evidence\n")
        good = [{"id": "x", "status": "OPEN", "upstream_pin": "3.3.2",
                 "evidence": "reports/evidence.txt", "rationale": "Observed in paired A/B report."}]
        assert not check_entries(root, good, verify_git=False)
        bad = json.loads(json.dumps(good))
        bad[0]["evidence"] = "reports/missing.txt"
        assert any("does not exist" in p for p in check_entries(root, bad, verify_git=False))
        bad = json.loads(json.dumps(good))
        bad[0]["status"] = "UNKNOWN"
        assert any("invalid status" in p for p in check_entries(root, bad, verify_git=False))
        emit_tsv(good, root / "potential-defects.tsv")
        assert "OPEN" in (root / "potential-defects.tsv").read_text()
    print("SELF-TEST PASS: potential defects ledger")
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--check", action="store_true")
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("--emit-tsv", type=Path)
    ap.add_argument("--root", type=Path, default=ROOT)
    ap.add_argument("--map", type=Path, default=MAP_FILE)
    args = ap.parse_args(argv)
    if args.self_test:
        return self_test()
    if not args.check and not args.emit_tsv:
        ap.print_help()
        return 2
    data = json.loads(args.map.read_text())
    if data.get("schema") != 1:
        print("BLOCKER: potential_defects schema must be 1")
        return 1
    if args.emit_tsv:
        emit_tsv(data["entries"], args.emit_tsv)
    if not args.check:
        return 0
    problems = check_entries(args.root, data["entries"])
    if problems:
        for p in problems:
            print(f"BLOCKER: {p}")
        print("POTENTIAL DEFECTS CHECK FAILED")
        return 1
    open_count = sum(1 for e in data["entries"] if e["status"] == "OPEN")
    print(f"POTENTIAL DEFECTS CHECK OK ({len(data['entries'])} tracked, {open_count} open)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
