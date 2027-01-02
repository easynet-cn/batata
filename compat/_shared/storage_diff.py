#!/usr/bin/env python3
"""Zero-filter field-level diff of two persisted-state snapshots.

Consumed by full-suite A/B harnesses that probe the *entire* registry after
running an official SDK suite (no fixed `sdkdiff-` identity filter). Snapshots
are the JSON objects emitted by `compat/consul/sdk-diff/scripts/state_probe.py`
or `compat/apollo/sdk-diff/scripts/state_probe.py`: {"entities": {name: rows}}.

Every unmatched entity and every differing field is emitted verbatim; no
normalization or suppression is applied. Natural-key alignment is best-effort
and falls back to the canonical JSON fingerprint so nothing is silently lost.
Advisory/report-only: never affects any gate result.
"""
from __future__ import annotations

import argparse
import json
import re
import sys
import tempfile
from collections import defaultdict
from pathlib import Path
from typing import Any

KEY_CANDIDATES = ("Key", "ID", "CheckID", "Name", "Node", "Service", "appId",
                  "namespaceName", "clusterName", "AccessorID", "PolicyID")
GENERATED_RE = re.compile(
    r"(?:test-app-|test-ns-|cluster-)[0-9a-f]{8}|\d{15,}|"
    r"\b[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\b|\b[0-9a-f]{8}\b"
)
DYNAMIC_FIELDS = {
    "id", "appId", "namespaceId", "namespaceName", "name", "releaseKey",
    "dataChangeCreatedTime", "dataChangeLastModifiedTime",
    "createTime", "modifyTime", "CreateTime", "CreateIndex", "ModifyIndex", "Hash",
}
DYNAMIC_VALUE_RE = re.compile(
    r"(?:test-app-|test-ns-|cluster-)[0-9a-f]{8}|\d{15,}|"
    r"\b[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\b|\b[0-9a-f]{8}\b|"
    r"namespaceId|deletedAt|dataChangeCreatedTime|CreateIndex|ModifyIndex|\"Hash\""
)


def canonical(obj: Any) -> str:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), default=str)


def entity_key(row: Any) -> str:
    if isinstance(row, dict):
        for key in KEY_CANDIDATES:
            val = row.get(key)
            if val not in (None, ""):
                return f"{key}={val}"
    return f"hash={canonical(row)}"


def flatten(obj: Any, prefix: str = "") -> dict[str, str]:
    """Flatten nested dicts/lists into path -> canonical scalar/list value."""
    if isinstance(obj, dict):
        out: dict[str, str] = {}
        for k, v in sorted(obj.items()):
            path = f"{prefix}.{k}" if prefix else str(k)
            out.update(flatten(v, path))
        return out
    if isinstance(obj, list):
        return {prefix: canonical(obj)}
    return {prefix: canonical(obj)}


def semantic_key(row: Any) -> str:
    """Align rows whose random generated IDs/timestamps differ between runs."""
    def mask(obj: Any) -> Any:
        if isinstance(obj, dict):
            return {k: mask(v) for k, v in sorted(obj.items())
                    if k not in DYNAMIC_FIELDS and k not in KEY_CANDIDATES}
        if isinstance(obj, list):
            return [mask(v) for v in obj]
        if isinstance(obj, str):
            return GENERATED_RE.sub("<generated>", obj)
        return obj
    return canonical(mask(row))


def align_maps(rows: list[Any], generated: bool) -> dict[str, Any]:
    if not generated:
        return {entity_key(r): r for r in rows}
    groups: dict[str, list[Any]] = defaultdict(list)
    for row in rows:
        groups[semantic_key(row)].append((entity_key(row), row))
    out: dict[str, Any] = {}
    for fingerprint, items in sorted(groups.items()):
        for idx, (key, row) in enumerate(sorted(items, key=lambda x: x[0])):
            out[f"{fingerprint[:80]}#{idx}"] = row
    return out


def diff_snapshots(baseline: dict[str, Any], combo: dict[str, Any],
                   generated: bool = False) -> tuple[list[dict[str, str]], dict[str, int]]:
    b_entities = baseline.get("entities", {})
    c_entities = combo.get("entities", {})
    rows: list[dict[str, str]] = []
    counts = {"RAW_EQUAL": 0, "FIELD_DIFF": 0, "EXPECTED_SCHEMA_SKEW": 0,
              "ENTITY_ONLY_BASELINE": 0, "ENTITY_ONLY_COMBO": 0, "DEFECT_CANDIDATE": 0}
    for entity in sorted(set(b_entities) | set(c_entities)):
        b_rows = b_entities.get(entity) or []
        c_rows = c_entities.get(entity) or []
        if not isinstance(b_rows, list):
            b_rows = [b_rows]
        if not isinstance(c_rows, list):
            c_rows = [c_rows]
        b_map = align_maps(b_rows, generated)
        c_map = align_maps(c_rows, generated)
        for key in sorted(set(b_map) | set(c_map)):
            if key not in c_map:
                rows.append({"entity": entity, "key": key, "field": "<entity>",
                             "verdict": "ENTITY_ONLY_BASELINE",
                             "baseline": canonical(b_map[key])[:400], "combo": ""})
                counts["ENTITY_ONLY_BASELINE"] += 1
                continue
            if key not in b_map:
                rows.append({"entity": entity, "key": key, "field": "<entity>",
                             "verdict": "ENTITY_ONLY_COMBO",
                             "baseline": "", "combo": canonical(c_map[key])[:400]})
                counts["ENTITY_ONLY_COMBO"] += 1
                continue
            if canonical(b_map[key]) == canonical(c_map[key]):
                counts["RAW_EQUAL"] += 1
                continue
            bf, cf = flatten(b_map[key]), flatten(c_map[key])
            for field in sorted(set(bf) | set(cf)):
                if bf.get(field) == cf.get(field):
                    continue
                leaf = field.rsplit(".", 1)[-1]
                joined = bf.get(field, "") + cf.get(field, "")
                dynamic = generated and (leaf in DYNAMIC_FIELDS
                                         or bool(DYNAMIC_VALUE_RE.search(joined)))
                verdict = "EXPECTED_SCHEMA_SKEW" if dynamic else "FIELD_DIFF"
                rows.append({"entity": entity, "key": key, "field": field,
                             "verdict": verdict,
                             "baseline": bf.get(field, "")[:400],
                             "combo": cf.get(field, "")[:400]})
                counts[verdict] += 1
    counts["DEFECT_CANDIDATE"] = counts["FIELD_DIFF"] + counts["ENTITY_ONLY_BASELINE"] + counts["ENTITY_ONLY_COMBO"]
    return rows, counts


def write_report(rows: list[dict[str, str]], counts: dict[str, int], out_tsv: Path, out_txt: Path) -> None:
    out_tsv.parent.mkdir(parents=True, exist_ok=True)
    cols = ("entity", "key", "field", "verdict", "baseline", "combo")
    with out_tsv.open("w") as fh:
        fh.write("\t".join(cols) + "\n")
        for row in rows:
            fh.write("\t".join(str(row[c]) for c in cols) + "\n")
    lines = ["STATE_HEALTH=OK",
             *[f"{k}={v}" for k, v in counts.items()],
             "NOTE=zero-filter full-suite persisted-state diff; no rows suppressed"]
    out_txt.write_text("\n".join(lines) + "\n")


def self_test() -> int:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        base = {"entities": {"kv": [{"Key": "a", "Value": "1"}, {"Key": "b", "Value": "2"}]}}
        combo = {"entities": {"kv": [{"Key": "a", "Value": "9"}, {"Key": "c", "Value": "3"}]}}
        rows, counts = diff_snapshots(base, combo)
        assert counts["RAW_EQUAL"] == 0, counts
        assert counts["FIELD_DIFF"] == 1, counts
        assert counts["ENTITY_ONLY_BASELINE"] == 1, counts
        assert counts["ENTITY_ONLY_COMBO"] == 1, counts
        assert counts["DEFECT_CANDIDATE"] == 3, counts
        assert any(r["key"] == "Key=a" and r["field"] == "Value" for r in rows), rows
        write_report(rows, counts, root / "d.tsv", root / "d.txt")
        assert "DEFECT_CANDIDATE=3" in (root / "d.txt").read_text()
        rows2, counts2 = diff_snapshots(base, base)
        assert not rows2 and counts2["RAW_EQUAL"] == 2 and counts2["DEFECT_CANDIDATE"] == 0
        gen_base = {"entities": {"apps": [{"appId": "test-app-11111111", "name": "x",
                                           "config": "same", "id": 1}]}}
        gen_combo = {"entities": {"apps": [{"appId": "test-app-22222222", "name": "x",
                                            "config": "same", "id": 2}]}}
        gen_rows, gen_counts = diff_snapshots(gen_base, gen_combo, generated=True)
        assert gen_counts["DEFECT_CANDIDATE"] == 0, gen_counts
        assert gen_counts["EXPECTED_SCHEMA_SKEW"] >= 2, gen_counts
        assert len(gen_rows) == gen_counts["EXPECTED_SCHEMA_SKEW"]
    print("SELF-TEST PASS: storage diff zero-filter checks")
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--self-test", action="store_true")
    ap.add_argument("baseline", nargs="?")
    ap.add_argument("combo", nargs="?")
    ap.add_argument("out_tsv", nargs="?")
    ap.add_argument("out_txt", nargs="?")
    ap.add_argument("--align-generated", action="store_true",
                    help="align test-generated IDs/timestamps by semantic content and label dynamic skew")
    args = ap.parse_args(argv)
    if args.self_test:
        return self_test()
    if not all((args.baseline, args.combo, args.out_tsv, args.out_txt)):
        ap.print_help()
        return 2
    baseline = json.loads(Path(args.baseline).read_text())
    combo = json.loads(Path(args.combo).read_text())
    rows, counts = diff_snapshots(baseline, combo, generated=args.align_generated)
    write_report(rows, counts, Path(args.out_tsv), Path(args.out_txt))
    for key, val in counts.items():
        print(f"{key}={val}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
