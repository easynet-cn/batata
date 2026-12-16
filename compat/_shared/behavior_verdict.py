"""Protocol-agnostic per-case behaviour verdicts for advisory SDK A/B harnesses.

Shared by compat/consul/sdk-ab (Phase 3 extraction). The Nacos harness keeps its
own copy so its recorded evidence chain is never modified by refactors; this
module is the canonical implementation for new harnesses.

State vocabulary: pass / fail / skip / absent (case not emitted by a run).
"""
from __future__ import annotations

SKIP_STATES = {"skipped", "disabled", "skip"}
ALL_VERDICTS = ("BOTH_PASS", "BOTH_FAIL", "BOTH_SKIP", "BASE_ONLY",
                "COMBO_ONLY", "REGRESSION", "GAIN", "REVIEW")

_TABLE = {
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


def verdict(baseline: str, combo: str) -> str:
    """REGRESSION = baseline PASS / combo FAIL; the primary actionable signal."""
    return _TABLE.get((baseline, combo), "REVIEW")


def go_cases(jsonl_text: str) -> dict[str, str]:
    """Parse `go test -json` text: last Action per Test wins."""
    import json
    cases: dict[str, str] = {}
    for line in jsonl_text.splitlines():
        if not line.strip():
            continue
        try:
            rec = json.loads(line)
        except json.JSONDecodeError:
            continue
        test, action = rec.get("Test"), rec.get("Action")
        if not test or not action:
            continue
        if action in ("pass", "fail", "skip"):
            cases[test] = "skip" if action in SKIP_STATES else action
    return cases
