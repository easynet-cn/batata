#!/usr/bin/env python3
"""Offline behaviour + response + state-delta analyzer for the AI A/B harness.

Compares deterministic business-step results from baseline (upstream Nacos
3.3.2) and batata. All verdicts are advisory/report-only; exit code is always 0.

Usage:
    analyze.py <report_run_dir>
    analyze.py --self-test

Inputs under <report_run_dir>:
    baseline/results.jsonl      batata/results.jsonl
    baseline/state.json         batata/state.json   (optional)

Outputs under <report_run_dir>:
    response-diff.tsv           per-step behaviour + field diff verdicts
    response-diff.jsonl         normalized left/right payloads for every diff
    state-diff.txt              filtered AI state delta verdicts
    summary.txt                 counts + top divergences
"""
from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

# Provably per-run / per-request fields only. Never normalize semantic fields
# such as status, version, labels, description, name, code or message.
DYNAMIC_KEYS = {
    "requestid", "traceid", "timestamp", "lastmodifiedtime", "gmtcreate",
    "gmtmodified", "createtime", "updatetime", "lastupdatedtime", "id",
    "md5", "contentdigest", "operator", "createdby", "modifiedby",
    "data_change_last_time", "data_change_created_time",
    # AgentSpecResource metadata.uniformId is a per-save timestamp.
    "uniformid",
    # A2A console `createdAt` / `updatedAt` are RFC3339 wall-clock timestamps
    # captured when the fixture agent is registered, so baseline and Batata
    # runs seconds apart always carry different values.
    "createdat", "updatedat", "releasedate", "release_date",
    # Import pipeline validation tokens are freshly minted per validate call.
    "validationtoken",
}
SENSITIVE_KEYS = {"token", "accesstoken", "password", "secret", "authorization", "credential"}


def _filter_matches(name: str, filter_name: str | None) -> bool:
    if not filter_name:
        return True
    if filter_name.endswith("-"):
        return name.startswith(filter_name)
    return name == filter_name


def normalize(
    value: Any,
    key: str = "",
    filter_name: str | None = None,
    dynamic_keys: set[str] | None = None,
) -> Any:
    low = key.lower()
    if low in SENSITIVE_KEYS:
        return "<redacted>"
    if low in DYNAMIC_KEYS or (dynamic_keys and low in dynamic_keys):
        return "<dynamic>"
    if low == "url" and isinstance(value, str) and "://" in value:
        # Deployment-topology normalization: upstream and batata runs are
        # reached through different proxy ports; compare scheme + path only.
        scheme, _, rest = value.partition("://")
        _, slash, path = rest.partition("/")
        return f"{scheme}://<host>/{path}" if slash else f"{scheme}://<host>"
    if filter_name and low in {"totalcount", "pagesavailable", "pagenumber"}:
        # Upstream's built-in AI seed corpus (~360 ai_resource* rows) changes
        # pagination counts while leaving our AB_PREFIX fixture rows unchanged.
        # Only the fixture rows are compared on filtered list steps.
        return "<seed-dependent>"
    if isinstance(value, dict):
        out = {
            k: normalize(v, k, filter_name, dynamic_keys)
            for k, v in value.items()
            if k != "extra"
        }
        return {k: out[k] for k in sorted(out)}
    if isinstance(value, list):
        items = [normalize(v, key, filter_name, dynamic_keys) for v in value]
        if filter_name and low in {"pageitems", "content", "items", "list", "skills"}:
            # Remove upstream seed rows so only our deterministic AB_PREFIX
            # fixtures participate in the comparison.
            kept = []
            for item in items:
                if isinstance(item, dict):
                    name = item.get("name", item.get("agentName", item.get("skillName", "")))
                    if name and not _filter_matches(str(name), filter_name):
                        continue
                kept.append(item)
            return kept
        return items
    return value


def top_level_code(body: Any) -> int | None:
    if isinstance(body, dict) and isinstance(body.get("code"), int):
        return body["code"]
    return None


def canonical(value: Any) -> str:
    return json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))


def first_diff(left: Any, right: Any, path: str = "$") -> str | None:
    if type(left) is not type(right):
        return f"{path}: type {type(left).__name__} != {type(right).__name__}"
    if isinstance(left, dict):
        for k in sorted(set(left) | set(right)):
            if k not in left:
                return f"{path}.{k}: missing on left"
            if k not in right:
                return f"{path}.{k}: missing on right"
            d = first_diff(left[k], right[k], f"{path}.{k}")
            if d:
                return d
        return None
    if isinstance(left, list):
        if len(left) != len(right):
            return f"{path}: len {len(left)} != {len(right)}"
        for i, (a, b) in enumerate(zip(left, right)):
            d = first_diff(a, b, f"{path}[{i}]")
            if d:
                return d
        return None
    if left != right:
        return f"{path}: {left!r} != {right!r}"
    return None


def read_results(path: Path) -> dict[str, dict]:
    if not path.exists():
        return {}
    out: dict[str, dict] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if not line.strip():
            continue
        rec = json.loads(line)
        out[rec["id"]] = rec
    return out


def behaviour_verdict(left: dict, right: dict) -> str:
    if left.get("observation_only"):
        return "OBSERVATION"
    l_ok = 200 <= left.get("status", 0) < 300 and top_level_code(left.get("body_json")) in (None, 0, 200)
    r_ok = 200 <= right.get("status", 0) < 300 and top_level_code(right.get("body_json")) in (None, 0, 200)
    if l_ok and r_ok:
        return "PASS"
    if l_ok and not r_ok:
        return "REGRESSION"
    if not l_ok and r_ok:
        return "BATATA_ONLY_SUCCESS"
    return "BOTH_FAIL"


def analyze(report_dir: Path) -> dict:
    left = read_results(report_dir / "baseline" / "results.jsonl")
    right = read_results(report_dir / "batata" / "results.jsonl")
    readback_left = read_results(report_dir / "baseline" / "readback.jsonl")
    readback_right = read_results(report_dir / "batata" / "readback.jsonl")
    if readback_left or readback_right:
        left = {**left, **{f"post_restart:{k}": v for k, v in readback_left.items()}}
        right = {**right, **{f"post_restart:{k}": v for k, v in readback_right.items()}}
    rows = []
    diff_records = []
    for step_id, lrec in left.items():
        rrec = right.get(step_id)
        if rrec is None:
            rows.append((step_id, lrec["group"], "MISSING_ON_BATATA", "", ""))
            continue
        verdict = behaviour_verdict(lrec, rrec)
        filter_name = lrec.get("filter_name") or rrec.get("filter_name")
        # Per-step dynamic keys are scoped to a single step, so strictness on
        # all other steps is preserved.
        dynamic_keys = {
            str(k).lower()
            for k in (lrec.get("dynamic_keys") or []) + (rrec.get("dynamic_keys") or [])
        }
        lbody = normalize(
            lrec.get("body_json") if lrec.get("body_json") is not None else lrec.get("body_text"),
            filter_name=filter_name,
            dynamic_keys=dynamic_keys,
        )
        rbody = normalize(
            rrec.get("body_json") if rrec.get("body_json") is not None else rrec.get("body_text"),
            filter_name=filter_name,
            dynamic_keys=dynamic_keys,
        )
        detail = ""
        if verdict == "PASS" or verdict == "OBSERVATION":
            d = first_diff(lbody, rbody)
            if d:
                detail = d
                if verdict == "PASS":
                    verdict = "RESPONSE_DIFF"
                diff_records.append({"id": step_id, "group": lrec["group"], "kind": "RESPONSE_DIFF", "detail": d,
                                     "baseline": lbody, "batata": rbody})
        else:
            lcode = top_level_code(lrec.get("body_json"))
            rcode = top_level_code(rrec.get("body_json"))
            detail = f"http {lrec.get('status')}/{lrec.get('error', '')} (code={lcode}) vs {rrec.get('status')}/{rrec.get('error', '')} (code={rcode})"
            diff_records.append({"id": step_id, "group": lrec["group"], "kind": verdict, "detail": detail,
                                 "baseline": lbody, "batata": rbody})
        rows.append((step_id, lrec["group"], verdict, str(lrec.get("status", "")), detail))

    tsv = ["step_id\tgroup\tverdict\tbaseline_http\tdetail"]
    for row in rows:
        tsv.append("\t".join(str(c).replace("\t", " ").replace("\n", " ") for c in row))
    (report_dir / "response-diff.tsv").write_text("\n".join(tsv) + "\n", encoding="utf-8")
    with (report_dir / "response-diff.jsonl").open("w", encoding="utf-8") as fh:
        for rec in diff_records:
            fh.write(json.dumps(rec, sort_keys=True, ensure_ascii=False) + "\n")

    # Filtered state delta (AB_PREFIX only; upstream AI seed excluded by driver).
    state_lines = []
    lstate_path = report_dir / "baseline" / "state.json"
    rstate_path = report_dir / "batata" / "state.json"
    state_diffs = 0
    if lstate_path.exists() and rstate_path.exists():
        ls = json.loads(lstate_path.read_text(encoding="utf-8"))
        rs = json.loads(rstate_path.read_text(encoding="utf-8"))
        for key in sorted(set(ls.get("lists", {})) | set(rs.get("lists", {}))):
            lv = normalize(ls.get("lists", {}).get(key, []), key=key)
            rv = normalize(rs.get("lists", {}).get(key, []), key=key)
            d = first_diff(lv, rv)
            if d:
                state_diffs += 1
                state_lines.append(f"STATE_DIFF {key}: {d}")
    (report_dir / "state-diff.txt").write_text(
        ("\n".join(state_lines) if state_lines else "STATE_DELTA PASS (no AB_PREFIX state differences)\n") + "\n",
        encoding="utf-8",
    )

    counts: dict[str, int] = {}
    for _, _, verdict, _, _ in rows:
        counts[verdict] = counts.get(verdict, 0) + 1
    summary = [
        f"ai-diff advisory report: {report_dir.name}",
        f"steps={len(rows)} counts={json.dumps(counts, sort_keys=True)}",
        f"readback_steps={len(readback_left)}",
        f"response_diffs={len(diff_records)} state_diffs={state_diffs}",
        "note=advisory only; verdicts do not affect any gate",
        "--- verdicts ---",
        *("\t".join(str(c) for c in row[:4]) for row in rows),
        "--- top divergences ---",
        *[f"{r['id']} [{r['kind']}] {r['detail'][:300]}" for r in diff_records[:20]],
        *state_lines[:20],
    ]
    (report_dir / "summary.txt").write_text("\n".join(summary) + "\n", encoding="utf-8")
    print("\n".join(summary[:6]))
    return {"counts": counts, "response_diffs": len(diff_records), "state_diffs": state_diffs}


def self_test() -> int:
    checks = 0

    def ok(cond: bool, label: str) -> None:
        nonlocal checks
        assert cond, label
        checks += 1

    ok(normalize({"timestamp": 123, "status": "published"}) == {"status": "published", "timestamp": "<dynamic>"},
       "dynamic keys tight")
    ok(normalize({"downloadCount": 2, "status": "published"})
       == {"downloadCount": 2, "status": "published"}, "downloadCount strict by default")
    ok(normalize({"downloadCount": 2, "status": "published"}, dynamic_keys={"downloadcount"})
       == {"downloadCount": "<dynamic>", "status": "published"}, "per-step dynamic key scoped")
    ok(normalize({"createdAt": "2027-01-01T09:15:07Z", "version": "1.0.0"})
       == {"createdAt": "<dynamic>", "version": "1.0.0"}, "A2A wall-clock timestamp normalized")
    ok(normalize({"token": "abc"}) == {"token": "<redacted>"}, "redaction")
    ok(first_diff({"a": 1, "b": 2}, {"a": 1, "b": 3}) == "$.b: 2 != 3", "field diff")
    ok(first_diff({"a": 1}, {"a": 1}) is None, "equal dicts")
    ok(first_diff([1], [1, 2]) == "$: len 1 != 2", "list len diff")
    ok(top_level_code({"code": 0}) == 0 and top_level_code({"code": 400}) == 400, "result code")
    ok(behaviour_verdict({"status": 200, "body_json": {"code": 0}},
                         {"status": 200, "body_json": {"code": 0}}) == "PASS", "pass verdict")
    ok(behaviour_verdict({"status": 200, "body_json": {"code": 0}},
                         {"status": 500, "body_json": {"code": 500}}) == "REGRESSION", "regression verdict")
    ok(behaviour_verdict({"status": 200, "body_json": {"code": 0}, "observation_only": True},
                         {"status": 404, "body_json": {"code": 404}, "observation_only": True}) == "OBSERVATION",
       "observation excluded")
    seeded = {"pageItems": [{"name": "seed-1"}, {"name": "ab-compat-skill", "status": "published"}]}
    norm = normalize(seeded, "pageItems", filter_name="ab-compat-skill")
    ok(len(norm["pageItems"]) == 1 and norm["pageItems"][0]["name"] == "ab-compat-skill", "seed skew filtered")
    seeded_page = {"totalCount": 120, "pagesAvailable": 6, "pageItems": [{"name": "ab-compat-skill"}]}
    norm_page = normalize(seeded_page, filter_name="ab-compat-skill")
    ok(norm_page["totalCount"] == "<seed-dependent>" and norm_page["pagesAvailable"] == "<seed-dependent>",
       "seed-dependent pagination normalized")
    ok(canonical({"b": 1, "a": 2}) == '{"a":2,"b":1}', "canonical json")
    ok(normalize({"url": "http://localhost:8080/registry/public/.well-known/skills/index.json"})
       == {"url": "http://<host>/registry/public/.well-known/skills/index.json"},
       "topology host normalized, path preserved")
    prefix_seeded = {"skills": [{"name": "seed"}, {"name": "ab-compat-x"}, {"name": "ab-compat-y"}]}
    ok(len(normalize(prefix_seeded, "skills", filter_name="ab-compat-")["skills"]) == 2,
       "prefix filter_name keeps scoped fixtures")
    ok(normalize({"validationToken": "abc-123"}) == {"validationToken": "<dynamic>"},
       "import validation token normalized")
    print(f"SELF-TEST PASS: {checks} cases")
    return 0


def main(argv: list[str]) -> int:
    if len(argv) == 2 and argv[1] == "--self-test":
        return self_test()
    if len(argv) == 2:
        analyze(Path(argv[1]))
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
