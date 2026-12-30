#!/usr/bin/env python3
"""Zero-filter raw field-level diff of persisted Nacos terminal-state snapshots.

Usage:
    state_diff.py <report_run_dir> <combo>

Compares:
    <report_run_dir>/baseline/state/pre.json  vs  <report_run_dir>/<combo>/state/pre.json
and verifies per-side persistence via:
    <state>/pre.json  vs  <state>/post.json   (after restarting the registry)

Unlike analyze.py (which normalizes a short dynamic allow-list for wire
exchanges), this tool performs NO value filtering and NO field whitelisting.
Every field present on either side is emitted to state-diff.tsv and
state-diff.jsonl, including `id`, `srcUser`, `srcIp`, `md5`, `content`,
timestamps, history extension info and one-sided fields. Aggregation in
state-diff-summary.txt only *labels* differences to keep real defects from
being buried; it never removes a row from the evidence files.

Advisory/report-only: never affects any gate result.
"""
from __future__ import annotations

import json
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

PERSISTED_ENTITIES = ("namespaces", "configs", "history", "gray_beta")
RUNTIME_ENTITIES = ("services", "instances")
ALL_ENTITIES = PERSISTED_ENTITIES + RUNTIME_ENTITIES

# Report-layer labels only; no field is ever dropped from the diff files.
# All keys are LOWERCASE leaf names because field_label lowercases before lookup.
# Report-layer labels for source-verified upstream 3.3.1 artifacts (not batata
# defects). Labels never filter or normalize evidence rows in state-diff.tsv /
# state-diff.jsonl; every field difference is still emitted and counted.
#   id / nid              RocksDB now persists a stable monotonic numeric
#                         `config_info.id` in CF_CONFIG_ID; upstream allocates
#                         Snowflake-style 19-digit IDs (ConfigBasicInfo#id
#                         Javadoc), so only concrete values differ across
#                         independent installations.
#   createTime et al.     Dynamic wall clock; Derby `his_config_info.gmt_create`
#                         defaults to '2010-05-05 00:00:00', and the v3 admin
#                         config list mapper leaves basic create/modify time 0.
#   opType                Derby `his_config_info.op_type CHAR(10)` pads with
#                         trailing spaces; batata emits trimmed operation codes.
#   configCount           Upstream Docker image bootstraps built-in config and
#                         AI resource assets (nacos.ai.*, nacos_internal,
#                         agentspec__enc.*); the count grows during startup
#                         (hundreds to ~2.3k). State probes scope formal
#                         configs to `sdkdiff-*`, so the namespace count is
#                         upstream seed-data skew, not a batata count bug.
#                         Batata reports its own actual config row count;
#                         never fabricate upstream's seed count to match.
SCHEMA_SKEW_FIELDS = {
    "id", "nid", "lastid", "createtime", "modifytime", "createdtime",
    "lastmodifiedtime", "gmtcreate", "gmtmodified", "pagesavailable",
    "pagenumber", "totalcount", "capturedat", "baseurl", "schemaversion",
    "optype", "configcount",
}

RecordMap = dict[tuple[str, str], dict[str, Any]]


def compact(value: Any, limit: int = 400) -> str:
    try:
        text = json.dumps(value, sort_keys=True, separators=(",", ":"), default=str)
    except Exception:
        text = str(value)
    return text if len(text) <= limit else text[: limit - 3] + "..."


def flatten(value: Any, prefix: str = "") -> dict[str, Any]:
    """Flatten a nested JSON object into dotted leaf paths, preserving raw values."""
    out: dict[str, Any] = {}
    if isinstance(value, dict):
        if not value and prefix:
            out[prefix] = {}
        for key, val in value.items():
            path = f"{prefix}.{key}" if prefix else str(key)
            if isinstance(val, dict):
                out.update(flatten(val, path))
            else:
                out[path] = val
    elif prefix:
        out[prefix] = value
    return out


def norm_tenant(value: Any) -> str:
    text = str(value or "")
    return "" if text in ("public", "") else text


def identity_of(entry: dict[str, Any]) -> tuple[str, str, str]:
    for source in (entry.get("basic"), entry.get("detail")):
        if isinstance(source, dict):
            data_id = str(source.get("dataId") or "")
            group = str(source.get("groupName") or source.get("group") or "")
            tenant = norm_tenant(source.get("tenant") or source.get("tenantId") or source.get("namespaceId"))
            if data_id or group:
                return tenant, group, data_id
    return "", "", ""


def add_record(records: RecordMap, entity: str, key: dict[str, Any], fields: Any) -> None:
    key_json = json.dumps(key, sort_keys=True, default=str)
    records[(entity, key_json)] = flatten(fields)


def build_records(snapshot: dict[str, Any] | None) -> RecordMap:
    if not isinstance(snapshot, dict):
        return {}
    entities = snapshot.get("entities", {})
    records: RecordMap = {}

    for row in entities.get("namespaces", []) or []:
        raw = row if isinstance(row, dict) else {"value": row}
        ns = str(raw.get("namespace") or raw.get("namespaceId") or raw.get("id") or "")
        add_record(records, "namespaces", {"namespace": norm_tenant(ns)}, raw)

    for entry in entities.get("configs", []) or []:
        tenant, group, data_id = identity_of(entry)
        add_record(
            records, "configs",
            {"tenant": tenant, "group": group, "dataId": data_id},
            {"basic": entry.get("basic"), "detail": entry.get("detail")},
        )

    # History rows are aligned by operation sequence within each semantic
    # group, NOT by auto-increment id/nid or timestamps. This keeps `id`,
    # `srcIp`, `srcUser`, `content` and `md5` visible as FIELD_DIFF rows
    # instead of turning them into one-sided entity mismatches.
    grouped: dict[tuple[str, str, str, str, str, str], list[dict[str, Any]]] = defaultdict(list)
    for entry in entities.get("history", []) or []:
        basic = entry.get("basic") if isinstance(entry.get("basic"), dict) else {}
        detail = entry.get("detail") if isinstance(entry.get("detail"), dict) else {}
        merged = {**basic, **detail}
        tenant, group, data_id = identity_of(entry)
        # Upstream's Derby CHAR(10) op_type is space-padded ("I         ")
        # while batata emits "I". Trim only for key alignment; the raw value
        # remains in the diff rows as a FIELD_DIFF.
        sem_key = (
            tenant, group, data_id,
            str(merged.get("opType") or "").strip(),
            str(merged.get("publishType") or "").strip(),
            str(merged.get("grayName") or "").strip(),
        )
        grouped[sem_key].append(entry)
    for sem_key, items in grouped.items():
        items.sort(key=lambda e: compact({
            "createdTime": (e.get("basic") or {}).get("createTime"),
            "modifyTime": (e.get("basic") or {}).get("modifyTime"),
            "id": (e.get("basic") or {}).get("id"),
            "content": (e.get("detail") or {}).get("content"),
        }))
        for index, entry in enumerate(items):
            key = {
                "tenant": sem_key[0], "group": sem_key[1], "dataId": sem_key[2],
                "opType": sem_key[3], "publishType": sem_key[4],
                "grayName": sem_key[5], "occurrence": index,
            }
            add_record(records, "history", key,
                       {"basic": entry.get("basic"), "detail": entry.get("detail")})

    for entry in entities.get("gray_beta", []) or []:
        key = entry.get("key") if isinstance(entry.get("key"), dict) else {}
        add_record(records, "gray_beta",
                   {"tenant": norm_tenant(key.get("tenant")),
                    "group": str(key.get("group") or ""),
                    "dataId": str(key.get("dataId") or "")},
                   entry.get("response"))

    for row in entities.get("services", []) or []:
        raw = row if isinstance(row, dict) else {"value": row}
        add_record(records, "services",
                   {"namespaceId": norm_tenant(raw.get("namespaceId")),
                    "name": str(raw.get("name") or "")},
                   raw)

    # Instance lists are expanded per instance so a single extra or missing
    # instance does not shift every other instance's field comparison.
    instance_counters: Counter[tuple[str, str, str, int, int, str]] = Counter()
    for entry in entities.get("instances", []) or []:
        key = entry.get("key") if isinstance(entry.get("key"), dict) else {}
        ns = norm_tenant(key.get("namespaceId"))
        name = str(key.get("name") or "")
        response = entry.get("response") if isinstance(entry.get("response"), dict) else {}
        body = response.get("body")
        if isinstance(body, list):
            for item in body:
                inst = item if isinstance(item, dict) else {"value": item}
                ip = str(inst.get("ip") or "")
                port = inst.get("port")
                cluster = str(inst.get("clusterName") or "")
                ephemeral = str(inst.get("ephemeral"))
                counter_key = (ns, name, ip, port if isinstance(port, int) else -1, cluster, ephemeral)
                idx = instance_counters[counter_key]
                instance_counters[counter_key] += 1
                add_record(records, "instances",
                           {"namespaceId": ns, "name": name,
                            "ip": ip, "port": port, "clusterName": cluster,
                            "ephemeral": ephemeral, "occurrence": idx},
                           {"status": response.get("status"), "instance": inst})
        else:
            add_record(records, "instances",
                       {"namespaceId": ns, "name": name, "occurrence": -1},
                       {"status": response.get("status"), "raw": body})
    return records


def load_snapshot(path: Path) -> dict[str, Any] | None:
    if not path.exists():
        return None
    try:
        return json.loads(path.read_text())
    except (json.JSONDecodeError, OSError):
        return None


def canonical_json(value: Any) -> Any:
    """Canonicalize JSON objects, including strings carrying nested JSON objects."""
    if isinstance(value, dict):
        return {k: canonical_json(v) for k, v in value.items()}
    if isinstance(value, list):
        return [canonical_json(v) for v in value]
    if isinstance(value, str):
        try:
            parsed = json.loads(value)
        except (json.JSONDecodeError, TypeError):
            return value
        if isinstance(parsed, (dict, list)):
            return canonical_json(parsed)
    return value


def json_key_order_only(left: Any, right: Any) -> bool:
    """True when two JSON-object strings differ only in key order."""
    if not isinstance(left, str) or not isinstance(right, str):
        return False
    try:
        a = json.loads(left)
        b = json.loads(right)
    except (json.JSONDecodeError, TypeError):
        return False
    return (
        isinstance(a, dict)
        and isinstance(b, dict)
        and canonical_json(a) == canonical_json(b)
    )


def field_label(path: str, left: Any = None, right: Any = None) -> str:
    leaf = path.split(".")[-1].lower()
    if leaf in SCHEMA_SKEW_FIELDS:
        return "EXPECTED_SCHEMA_SKEW"
    if leaf in ("extinfo", "grayrule") and json_key_order_only(left, right):
        return "EXPECTED_SCHEMA_SKEW"
    return "DEFECT_CANDIDATE"


def diff_records(
    left: RecordMap,
    right: RecordMap,
    entities: tuple[str, ...] = ALL_ENTITIES,
) -> tuple[list[dict[str, Any]], dict[str, int]]:
    """Emit every field difference with zero filtering."""
    rows: list[dict[str, Any]] = []
    counts: Counter[str] = Counter()
    for (entity, key_json), l_fields in sorted(left.items()):
        if entity not in entities:
            continue
        r_fields = right.get((entity, key_json))
        if r_fields is None:
            counts["ENTITY_ONLY_BASELINE"] += 1
            rows.append({
                "entity": entity, "key": key_json, "field": "*",
                "verdict": "ENTITY_ONLY_BASELINE",
                "baseline": compact(l_fields), "combo": "", "label": "DEFECT_CANDIDATE",
            })
            continue
        for path, l_val in sorted(l_fields.items()):
            if path not in r_fields:
                counts["FIELD_ONLY_BASELINE"] += 1
                rows.append({
                    "entity": entity, "key": key_json, "field": path,
                    "verdict": "FIELD_ONLY_BASELINE",
                    "baseline": compact(l_val), "combo": "",
                    "label": field_label(path, l_val, None),
                })
            elif l_val != r_fields[path]:
                counts["FIELD_DIFF"] += 1
                rows.append({
                    "entity": entity, "key": key_json, "field": path,
                    "verdict": "FIELD_DIFF",
                    "baseline": compact(l_val), "combo": compact(r_fields[path]),
                    "label": field_label(path, l_val, r_fields[path]),
                })
            else:
                counts["RAW_EQUAL"] += 1
        for path, r_val in sorted(r_fields.items()):
            if path not in l_fields:
                counts["FIELD_ONLY_COMBO"] += 1
                rows.append({
                    "entity": entity, "key": key_json, "field": path,
                    "verdict": "FIELD_ONLY_COMBO",
                    "baseline": "", "combo": compact(r_val),
                    "label": field_label(path, None, r_val),
                })
    for (entity, key_json), r_fields in sorted(right.items()):
        if entity in entities and (entity, key_json) not in left:
            counts["ENTITY_ONLY_COMBO"] += 1
            rows.append({
                "entity": entity, "key": key_json, "field": "*",
                "verdict": "ENTITY_ONLY_COMBO",
                "baseline": "", "combo": compact(r_fields), "label": "DEFECT_CANDIDATE",
            })
    return rows, dict(counts)


def write_tsv(path: Path, rows: list[dict[str, Any]]) -> None:
    columns = ("entity", "key", "field", "verdict", "baseline", "combo", "label")
    with path.open("w") as handle:
        handle.write("\t".join(columns) + "\n")
        for row in rows:
            handle.write("\t".join(str(row.get(c, "")).replace("\t", " ").replace("\n", " ")
                                   for c in columns) + "\n")


def restart_status(pre: dict[str, Any] | None, post: dict[str, Any] | None) -> tuple[str, int]:
    if pre is None or post is None:
        return "INCOMPLETE", 0
    rows, _ = diff_records(build_records(pre), build_records(post), PERSISTED_ENTITIES)
    return ("OK" if not rows else "DIFF"), len(rows)


def analyze(run_dir: Path, combo: str) -> dict[str, int]:
    out_dir = run_dir / combo / "state"
    out_dir.mkdir(parents=True, exist_ok=True)
    base_pre = load_snapshot(run_dir / "baseline" / "state" / "pre.json")
    combo_pre = load_snapshot(run_dir / combo / "state" / "pre.json")
    base_post = load_snapshot(run_dir / "baseline" / "state" / "post.json")
    combo_post = load_snapshot(run_dir / combo / "state" / "post.json")

    left_records = build_records(base_pre)
    right_records = build_records(combo_pre)
    rows, counts = diff_records(left_records, right_records)
    write_tsv(out_dir / "state-diff.tsv", rows)
    with (out_dir / "state-diff.jsonl").open("w") as handle:
        for row in rows:
            handle.write(json.dumps(row, sort_keys=True, default=str) + "\n")

    # Full raw snapshots are already in state/{pre,post}.json; also emit the
    # aligned normalized record view for offline re-derivation.
    for name, records in (("baseline", left_records), ("combo", right_records)):
        with (out_dir / f"aligned-{name}.jsonl").open("w") as handle:
            for (entity, key_json), fields in sorted(records.items()):
                handle.write(json.dumps(
                    {"entity": entity, "key": key_json, "fields": fields},
                    sort_keys=True, default=str) + "\n")

    b_restart, b_restart_rows = restart_status(base_pre, base_post)
    c_restart, c_restart_rows = restart_status(combo_pre, combo_post)
    restart_rows, _ = diff_records(
        build_records(base_post), build_records(combo_post), PERSISTED_ENTITIES
    )
    write_tsv(out_dir / "state-restart-diff.tsv", restart_rows)

    base_health = "MISSING" if base_pre is None else base_pre.get("health", {}).get("STATE_HEALTH", "MISSING")
    combo_health = "MISSING" if combo_pre is None else combo_pre.get("health", {}).get("STATE_HEALTH", "MISSING")
    state_health = (
        "INCOMPLETE"
        if base_pre is None or combo_pre is None
        or base_health != "OK" or combo_health != "OK"
        or b_restart != "OK" or c_restart != "OK"
        else "OK"
    )

    by_field: dict[tuple[str, str], int] = Counter()
    by_label: Counter[str] = Counter()
    for row in rows:
        by_field[(row["entity"], row["field"])] += 1
        by_label[row["label"]] += 1

    lines = [
        f"combo={combo}",
        f"STATE_HEALTH={state_health}",
        f"BASELINE_PROBE_HEALTH={base_health}",
        f"COMBO_PROBE_HEALTH={combo_health}",
        f"BASELINE_SCOPE_SKIPPED_CONFIGS={(base_pre or {}).get('health', {}).get('scope', {}).get('skipped_configs', 'N/A')}",
        f"COMBO_SCOPE_SKIPPED_CONFIGS={(combo_pre or {}).get('health', {}).get('scope', {}).get('skipped_configs', 'N/A')}",
        f"RESTART_CONSISTENCY_BASELINE={b_restart} (persisted_diff_rows={b_restart_rows})",
        f"RESTART_CONSISTENCY_COMBO={c_restart} (persisted_diff_rows={c_restart_rows})",
        f"POST_RESTART_STATE_DIFF_ROWS={len(restart_rows)}",
        "",
        "# Zero-filter verdicts: every field difference is recorded in state-diff.tsv/jsonl.",
        "# Labels are report-layer triage only and never remove evidence rows.",
    ]
    for key, val in sorted(counts.items()):
        lines.append(f"{key}={val}")
    lines.append("")
    lines.append("--- by label ---")
    for label, val in sorted(by_label.items()):
        lines.append(f"{label}={val}")
    lines.append("")
    lines.append("--- by entity.field (differing rows only) ---")
    for (entity, field), val in sorted(by_field.items(), key=lambda kv: (-kv[1], kv[0])):
        lines.append(f"{val}\t{entity}.{field}\t{field_label(field)}")
    (out_dir / "state-diff-summary.txt").write_text("\n".join(lines) + "\n")
    return counts


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    run_dir, combo = Path(argv[1]), argv[2]
    if not (run_dir / "baseline" / "captures").exists():
        print("missing baseline captures", file=sys.stderr)
        return 1
    counts = analyze(run_dir, combo)
    summary = (run_dir / combo / "state" / "state-diff-summary.txt")
    for line in summary.read_text().splitlines():
        if line.startswith(("STATE_HEALTH=", "PROBE_HEALTH=", "RESTART_CONSISTENCY_", "DEFECT_CANDIDATE=", "EXPECTED_SCHEMA_SKEW=")):
            print(line)
    for key, val in sorted(counts.items()):
        print(f"{key}={val}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
