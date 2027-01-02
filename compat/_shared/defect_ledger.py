#!/usr/bin/env python3
"""Fail-closed ledger for upstream A/B differential findings.

Advisory A/B harnesses never fail a build by themselves, but a *new* or
*unexplained* difference between upstream and batata is exactly where product
defects hide. This tool extracts aggregate defect signals from the latest
report of every compat harness and requires each one to be accounted for in
``defect-ledger.json`` with an explicit status, upstream pin, rationale and an
anchor that exists in the repository.

Any signal without a matching ledger entry, or whose count exceeds the
registered cap, is a blocker. ``--self-test`` proves the fail-closed behaviour
on synthetic reports without touching the real ones.
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import tempfile
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_LEDGER = Path(__file__).resolve().parent / "defect-ledger.json"
HARNESS_REPORT_DIRS = {
    "nacos-sdk-ab": "reports/compat-sdk-ab",
    "nacos-sdk-diff": "reports/compat-sdk-diff",
    "nacos-rust-sdk-ab": "reports/compat-rust-sdk-ab",
    "nacos-ai-diff": "reports/compat-ai-diff",
    "apollo-sdk-ab": "reports/compat-apollo-sdk-ab",
    "apollo-sdk-diff": "reports/compat-apollo-sdk-diff",
    "consul-sdk-ab": "reports/compat-consul-sdk-ab",
    "consul-sdk-diff": "reports/compat-consul-sdk-diff",
    "consul-rust-sdk-ab": "reports/compat-consul-rust-sdk-ab",
    "consul-rust-full": "reports/compat-consul-rust-full",
}
VALID_STATUS = {"FIXED", "UPSTREAM_DIVERGENCE", "KNOWN_GAP"}
RUN_ID_RE = re.compile(r"^\d{8}")
LABEL_RE = re.compile(r"^\[([^\]]+)\]\s*(.*)$")
KV_RE = re.compile(r"\b([A-Z_]+)=(\d+)\b")
BARE_ABSENT_RE = re.compile(r"^([A-Z_]+)\s*$")

# Signal kinds that are always actionable: a non-zero count means an
# untracked contract defect, even if a ledger entry tries to cap them.
HARD_FAIL_SIGNALS = {"root_cause.shared_contract_defect", "root_cause.sdk_wire_defect"}
SIGNAL_KINDS = (
    "behavior.regression",
    "wire.mismatch",
    "state.defect_candidate",
    "ai.response_diff",
    "ai.state_diff",
    "root_cause.shared_contract_defect",
    "root_cause.sdk_wire_defect",
)


def latest_run(reports_root: Path, relative: str) -> Path | None:
    base = reports_root / relative
    if not base.is_dir():
        return None
    runs = [p for p in base.iterdir() if p.is_dir() and RUN_ID_RE.match(p.name)]
    if not runs:
        return None
    return max(runs, key=lambda p: (p.name, p.stat().st_mtime))


def _merge_labeled(counts: dict[str, int], label: str, kind: str, value: int) -> None:
    """Deduplicate repeated summary lines by (section, kind, label)."""
    counts[(label, kind)] = max(counts.get((label, kind), 0), value)


def _extract_signal_kinds(text: str) -> dict[str, int]:
    """Return max count per signal kind from a single summary file."""
    out: dict[str, int] = {}
    labeled: dict[tuple[str, str], int] = {}
    unlabeled: dict[str, int] = {}
    for line in text.splitlines():
        line = line.strip()
        m = LABEL_RE.match(line)
        label = m.group(1) if m else ""
        body = m.group(2) if m else line
        if label == "total":
            label = ""
        for kind, raw in KV_RE.findall(body):
            val = int(raw)
            if label:
                _merge_labeled(labeled, label, kind, val)
            else:
                unlabeled[kind] = max(unlabeled.get(kind, 0), val)
        if not label and BARE_ABSENT_RE.match(line) and line == "SHARED_CONTRACT_DEFECT":
            unlabeled["SHARED_CONTRACT_DEFECT"] = 1
    mapping = {
        "REGRESSION": "behavior.regression",
        "MISMATCH": "wire.mismatch",
        "DEFECT_CANDIDATE": "state.defect_candidate",
        "SHARED_CONTRACT_DEFECT": "root_cause.shared_contract_defect",
        "DISTINCT_SDK_WIRE_DEFECTS": "root_cause.sdk_wire_defect",
    }
    for (_, kind), val in labeled.items():
        if kind in mapping:
            sig = mapping[kind]
            out[sig] = out.get(sig, 0) + val
    for kind, val in unlabeled.items():
        if kind in mapping:
            sig = mapping[kind]
            # Labeled lines already cover the same evidence whenever present.
            if sig not in out:
                out[sig] = val
    for line in text.splitlines():
        m = re.match(r"^response_diffs=(\d+)\s+state_diffs=(\d+)", line.strip())
        if m:
            out["ai.response_diff"] = int(m.group(1))
            out["ai.state_diff"] = int(m.group(2))
    return out


def extract_signals(reports_root: Path) -> list[dict]:
    """Aggregate latest-run defect signals for all known harnesses."""
    signals: list[dict] = []
    for harness, rel in HARNESS_REPORT_DIRS.items():
        run = latest_run(reports_root, rel)
        if run is None:
            continue
        aggregated: dict[str, int] = defaultdict(int)
        for path in sorted(run.rglob("*")):
            if path.suffix not in (".txt", ".tsv", ".jsonl") or not path.is_file():
                continue
            if path.name in ("summary.txt", "behavior-summary.txt", "state-diff-summary.txt",
                             "storage-diff-summary.txt", "state-analyzer.txt", "root-cause-summary.txt",
                             "wire-summary.txt", "response-diff-summary.txt",
                             "wire-client-summary.txt", "analyzer.txt"):
                for sig, val in _extract_signal_kinds(path.read_text(errors="replace")).items():
                    aggregated[sig] = max(aggregated[sig], val)
        if aggregated:
            signals.append({
                "harness": harness,
                "run": run.name,
                "counts": {sig: aggregated[sig] for sig in SIGNAL_KINDS if aggregated.get(sig, 0) > 0},
            })
    return signals


def load_ledger(path: Path) -> dict:
    data = json.loads(path.read_text())
    if data.get("schema") != 1 or not isinstance(data.get("entries"), list):
        raise ValueError("ledger schema must be 1 with an entries list")
    return data


def validate_ledger(ledger: dict, root: Path) -> list[str]:
    problems: list[str] = []
    pins = ledger.get("upstream_pins", {})
    if not isinstance(pins, dict) or not pins:
        problems.append("ledger.upstream_pins must be a non-empty map")
    seen: set[str] = set()
    for entry in ledger.get("entries", []):
        eid = entry.get("id", "<unnamed>")
        if eid in seen:
            problems.append(f"{eid}: duplicate ledger id")
        seen.add(eid)
        if entry.get("status") not in VALID_STATUS:
            problems.append(f"{eid}: invalid status {entry.get('status')!r}")
        if entry.get("harness") not in HARNESS_REPORT_DIRS:
            problems.append(f"{eid}: unknown harness {entry.get('harness')!r}")
        if entry.get("signal") not in SIGNAL_KINDS:
            problems.append(f"{eid}: unknown signal {entry.get('signal')!r}")
        cap = entry.get("max_count")
        if not isinstance(cap, int) or cap < 0:
            problems.append(f"{eid}: max_count must be a non-negative int")
        pin = entry.get("upstream_pin")
        if not isinstance(pin, str) or pin not in pins.values():
            problems.append(f"{eid}: upstream_pin {pin!r} not in upstream_pins")
        rationale = entry.get("rationale", "")
        if not isinstance(rationale, str) or len(rationale.strip()) < 20:
            problems.append(f"{eid}: rationale must be at least 20 characters")
        anchor = entry.get("anchor", "")
        if not isinstance(anchor, str) or not (root / anchor).exists():
            problems.append(f"{eid}: anchor {anchor!r} does not exist in repository")
        if entry.get("status") == "FIXED" and not entry.get("fix_commit"):
            problems.append(f"{eid}: FIXED entry requires fix_commit")
        if entry.get("signal") in HARD_FAIL_SIGNALS and cap != 0:
            problems.append(f"{eid}: hard-fail signal max_count must be 0")
    return problems


def evaluate(ledger: dict, signals: list[dict], root: Path) -> tuple[list[str], list[str]]:
    """Return (blockers, classification lines)."""
    blockers = validate_ledger(ledger, root)
    lines: list[str] = []
    entries = ledger.get("entries", [])
    for item in signals:
        harness, run = item["harness"], item["run"]
        for sig, count in item["counts"].items():
            matching = [e for e in entries if e.get("harness") == harness and e.get("signal") == sig]
            cap = sum(int(e.get("max_count", 0)) for e in matching if e.get("status") in VALID_STATUS)
            if sig in HARD_FAIL_SIGNALS:
                if count > 0 or cap > 0:
                    blockers.append(f"{harness}/{run}: {sig}={count} (hard-fail signal must be 0)")
                else:
                    lines.append(f"OK {harness}/{run}: {sig}={count}")
                continue
            if not matching:
                blockers.append(f"{harness}/{run}: UNCLASSIFIED {sig}={count} (no ledger entry)")
            elif count > cap:
                blockers.append(f"{harness}/{run}: CAP_EXCEEDED {sig}={count} (cap={cap})")
            else:
                statuses = ",".join(sorted({e["status"] for e in matching}))
                lines.append(f"OK {harness}/{run}: {sig}={count} <= {cap} [{statuses}]")
    return blockers, lines


def self_test() -> int:
    ledger = {
        "schema": 1,
        "upstream_pins": {"nacos": "3.3.2", "consul": "2.1.1", "apollo": "3.1.0"},
        "entries": [
            {"id": "sample-wire", "harness": "nacos-sdk-ab", "signal": "wire.mismatch",
             "status": "KNOWN_GAP", "max_count": 2,
             "rationale": "Known dynamic createTime order difference in captured responses.",
             "anchor": "docs/compat/nacos/features.md", "upstream_pin": "3.3.2"},
            {"id": "sample-state", "harness": "consul-sdk-diff", "signal": "state.defect_candidate",
             "status": "UPSTREAM_DIVERGENCE", "max_count": 1,
             "rationale": "Upstream ephemeral autopilot probe entity has no persisted batata counterpart.",
             "anchor": "docs/compat/consul/features.md", "upstream_pin": "2.1.1"},
            {"id": "sample-contract", "harness": "nacos-rust-sdk-ab",
             "signal": "root_cause.shared_contract_defect", "status": "KNOWN_GAP",
             "max_count": 0, "rationale": "Zero shared contract defects is the required baseline.",
             "anchor": "docs/compat/nacos/features.md", "upstream_pin": "3.3.2"},
        ],
    }
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "docs/compat/nacos").mkdir(parents=True)
        (root / "docs/compat/consul").mkdir(parents=True)
        (root / "docs/compat/nacos/features.md").write_text("# nacos\n")
        (root / "docs/compat/consul/features.md").write_text("# consul\n")
        reports = root / "reports"
        nacos = reports / "compat-sdk-ab/20270101-clean"
        consul = reports / "compat-consul-sdk-diff/20270101-clean"
        nacos.mkdir(parents=True)
        consul.mkdir(parents=True)
        (nacos / "summary.txt").write_text("[java A/B] MISMATCH=2\n")
        (consul / "state-diff-summary.txt").write_text("[acl-off-batata] DEFECT_CANDIDATE=1\n")
        signals = extract_signals(root)
        blockers, _ = evaluate(ledger, signals, root)
        assert not blockers, blockers

        # 1. New unclassified regression must be caught.
        (nacos / "behavior-summary.txt").write_text("REGRESSION=1\n")
        blockers, _ = evaluate(ledger, extract_signals(root), root)
        assert any("UNCLASSIFIED behavior.regression=1" in b for b in blockers), blockers
        (nacos / "behavior-summary.txt").unlink()

        # 2. Exceeding a registered cap must be caught.
        (nacos / "summary.txt").write_text("[java A/B] MISMATCH=3\n")
        blockers, _ = evaluate(ledger, extract_signals(root), root)
        assert any("CAP_EXCEEDED wire.mismatch=3" in b for b in blockers), blockers
        (nacos / "summary.txt").write_text("[java A/B] MISMATCH=2\n")

        # 3. Hard-fail contract defect must be caught even with a positive cap.
        bad = json.loads(json.dumps(ledger))
        bad["entries"][2]["max_count"] = 5
        (reports / "compat-rust-sdk-ab/20270101-clean").mkdir(parents=True)
        (reports / "compat-rust-sdk-ab/20270101-clean/root-cause-summary.txt").write_text(
            "SHARED_CONTRACT_DEFECT=1\n")
        blockers, _ = evaluate(bad, extract_signals(root), root)
        assert any("hard-fail signal" in b for b in blockers), blockers

        # 4. Invalid anchor / pin / rationale must be caught.
        bad = json.loads(json.dumps(ledger))
        bad["entries"][0]["anchor"] = "does/not/exist.md"
        assert any("anchor" in b for b in validate_ledger(bad, root))
        bad = json.loads(json.dumps(ledger))
        bad["entries"][0]["upstream_pin"] = "9.9.9"
        assert any("upstream_pin" in b for b in validate_ledger(bad, root))
        bad = json.loads(json.dumps(ledger))
        bad["entries"][0]["rationale"] = "too short"
        assert any("rationale" in b for b in validate_ledger(bad, root))
    print("SELF-TEST PASS: defect ledger fail-closed checks")
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--check", action="store_true", help="validate ledger against latest compat reports")
    ap.add_argument("--self-test", action="store_true", help="run hermetic fail-closed self-test")
    ap.add_argument("--reports-root", type=Path, default=ROOT)
    ap.add_argument("--ledger", type=Path, default=DEFAULT_LEDGER)
    ap.add_argument("--json", action="store_true", help="emit machine-readable signals")
    args = ap.parse_args(argv)
    if args.self_test:
        return self_test()
    if not args.check and not args.json:
        ap.print_help()
        return 2
    try:
        ledger = load_ledger(args.ledger)
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        print(f"DEFECT LEDGER ERROR: {exc}")
        return 1
    signals = extract_signals(args.reports_root)
    if args.json:
        print(json.dumps({"ledger": ledger, "signals": signals}, indent=2))
        return 0
    blockers, lines = evaluate(ledger, signals, args.reports_root)
    for line in lines:
        print(line)
    if blockers:
        for b in blockers:
            print(f"BLOCKER: {b}")
        print("DEFECT LEDGER FAILED")
        return 1
    print(f"DEFECT LEDGER OK ({len(signals)} harnesses, {len(ledger['entries'])} registered entries)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
