#!/usr/bin/env python3
"""Zero-filter raw field-level diff of persisted Consul terminal-state snapshots.

Usage:
    state_diff.py <report_run_dir> <acl-combo>

Where <acl-combo> is one of acl-off-baseline, acl-off-batata, acl-on-baseline,
acl-on-batata. Compares:
    <report>/<acl>/baseline/state/pre.json  vs  <report>/<acl>/<combo>/state/pre.json
and verifies per-side persistence via:
    <state>/pre.json  vs  <state>/post.json   (after restarting the registry)

Unlike analyze.py (which normalizes a short dynamic allow-list for wire
exchanges), this tool performs NO value filtering and NO field whitelisting.
Every field present on either side is emitted to state-diff.tsv and
state-diff.jsonl. Aggregation in state-diff-summary.txt only *labels*
differences so per-cluster Raft indexes and generated UUIDs do not bury real
semantic defects; it never removes a row from the evidence files.

Advisory/report-only: never affects any gate result.
"""
from __future__ import annotations

import json
import sys
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

PERSISTED_ENTITIES = (
    "kv", "sessions", "config_entries", "intentions",
    "acl_policies", "acl_tokens", "acl_roles", "acl_binding_rules",
    "catalog_services", "catalog_nodes",
)
RUNTIME_ENTITIES = ("agent_services", "agent_checks")
ALL_ENTITIES = PERSISTED_ENTITIES + RUNTIME_ENTITIES

# Report-layer labels only; no field is ever dropped from the diff files.
# All keys are LOWERCASE leaf names. Grounded in upstream Consul 2.1.1 source:
#   agent/structs/structs.go DirEntry embeds RaftIndex (CreateIndex /
#   ModifyIndex) and carries LockIndex plus a generated Session UUID;
#   agent/structs/structs.go Session embeds RaftIndex and has a generated ID;
#   ACL policy/token/role IDs, accessor/secret IDs and intention IDs are
#   server-generated UUIDs (no client-supplied identity in the 2.1.1 API).
SCHEMA_SKEW_FIELDS = {
    "createindex", "modifyindex", "lockindex", "raftindex", "lastindex",
    "lastterm", "id", "session", "accessorid", "secretid", "policyid",
    "roleid", "lockdelay", "ltime", "knownleader", "lastcontact",
    "x-consul-index", "capturedat", "baseurl", "schemaversion",
    "hash", "node", "address", "datacenter", "taggedaddresses",
    "version", "stablesince", "createat", "serfprotocolmin",
    "serfprotocolmax", "serfprotocolcur",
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


def add_record(records: RecordMap, entity: str, key: dict[str, Any], fields: Any) -> None:
    key_json = json.dumps(key, sort_keys=True, default=str)
    records[(entity, key_json)] = flatten(fields)


def grouped_rows(
    rows: list[Any],
    group_fn,
    key_fn,
) -> list[tuple[dict[str, Any], Any]]:
    """Align repeated rows by semantic key + stable occurrence, not random IDs."""
    groups: dict[Any, list[Any]] = defaultdict(list)
    for row in rows:
        groups[group_fn(row)].append(row)
    out: list[tuple[dict[str, Any], Any]] = []
    for sem_key, items in groups.items():
        items.sort(key=compact)
        for index, item in enumerate(items):
            out.append((key_fn(sem_key, index), item))
    return out


def build_records(snapshot: dict[str, Any] | None) -> RecordMap:
    if not isinstance(snapshot, dict):
        return {}
    entities = snapshot.get("entities", {})
    records: RecordMap = {}

    # KV: natural key is the verbatim Consul key path.
    for row in entities.get("kv", []) or []:
        raw = row if isinstance(row, dict) else {"value": row}
        add_record(records, "kv", {"Key": str(raw.get("Key") or "")}, raw)

    # Sessions: align by client-supplied Name + Node + Behavior + TTL; keep the
    # generated UUID `ID` and Raft indexes visible as FIELD_DIFF rows.
    sessions = [r if isinstance(r, dict) else {"value": r} for r in entities.get("sessions", []) or []]
    for key, row in grouped_rows(
        sessions,
        lambda r: (r.get("Name"), r.get("Node"), r.get("Behavior"), r.get("TTL")),
        lambda sem, idx: {"Name": sem[0], "Node": sem[1], "Behavior": sem[2], "TTL": sem[3], "occurrence": idx},
    ):
        add_record(records, "sessions", key, row)

    # Config entries: (Kind, Name) is the unique storage identity.
    for row in entities.get("config_entries", []) or []:
        raw = row if isinstance(row, dict) else {"value": row}
        add_record(records, "config_entries",
                   {"Kind": str(raw.get("Kind") or ""), "Name": str(raw.get("Name") or "")}, raw)

    # Intentions: (SourceName, DestinationName) plus occurrence for duplicates.
    intentions = [r if isinstance(r, dict) else {"value": r} for r in entities.get("intentions", []) or []]
    for key, row in grouped_rows(
        intentions,
        lambda r: (r.get("SourceName"), r.get("DestinationName")),
        lambda sem, idx: {"SourceName": sem[0], "DestinationName": sem[1], "occurrence": idx},
    ):
        add_record(records, "intentions", key, row)

    # ACL objects: align by Name; IDs/accessors/secrets remain visible as diffs.
    for entity, name_key in (
        ("acl_policies", "Name"), ("acl_tokens", "Name"),
        ("acl_roles", "Name"), ("acl_binding_rules", "BindName"),
    ):
        rows = [r if isinstance(r, dict) else {"value": r} for r in entities.get(entity, []) or []]
        for key, row in grouped_rows(
            rows,
            lambda r, nk=name_key: (r.get(nk), r.get("Description")),
            lambda sem, idx, nk=name_key: {nk: sem[0], "Description": sem[1], "occurrence": idx},
        ):
            add_record(records, entity, key, row)

    # Catalog services (probe wraps dict entries as {Key: name, **value}).
    for row in entities.get("catalog_services", []) or []:
        raw = row if isinstance(row, dict) else {"value": row}
        add_record(records, "catalog_services", {"name": str(raw.get("Key") or "")}, raw)

    # Catalog nodes: align by Node name + occurrence.
    nodes = [r if isinstance(r, dict) else {"value": r} for r in entities.get("catalog_nodes", []) or []]
    for key, row in grouped_rows(
        nodes,
        lambda r: (r.get("Node"),),
        lambda sem, idx: {"Node": sem[0], "occurrence": idx},
    ):
        add_record(records, "catalog_nodes", key, row)

    # Agent-local services/checks: align by ID/CheckID + Service/ServiceID.
    for entity, id_keys, svc_key in (
        ("agent_services", ("ID", "Key"), "Service"),
        ("agent_checks", ("CheckID", "Key"), "ServiceID"),
    ):
        rows = [r if isinstance(r, dict) else {"value": r} for r in entities.get(entity, []) or []]
        for row in rows:
            ident = next((str(row.get(k)) for k in id_keys if row.get(k)), "")
            add_record(records, entity,
                       {"id": ident, svc_key: str(row.get(svc_key) or "")}, row)
    return records


def load_snapshot(path: Path) -> dict[str, Any] | None:
    if not path.exists():
        return None
    try:
        return json.loads(path.read_text())
    except (json.JSONDecodeError, OSError):
        return None


def field_label(path: str) -> str:
    parts = path.split(".")
    leaf = parts[-1].lower()
    # Node.TaggedAddresses is derived from the agent's container LAN IP at
    # startup (agent/structs/structs.go), so independent containers never match.
    if "taggedaddresses" in (p.lower() for p in parts) or leaf in SCHEMA_SKEW_FIELDS:
        return "EXPECTED_SCHEMA_SKEW"
    return "DEFECT_CANDIDATE"


def canonical_restart_records(snapshot: dict[str, Any] | None) -> RecordMap:
    """Strip container-network artifacts from the per-side restart check only.

    The A/B zero-filter diff and all evidence files remain untouched; this
    avoids mistaking a podman container IP change or serf node index refresh
    for a persistence failure, while still strictly checking that curated KV,
    sessions, config entries, intentions, ACL objects and catalog services
    survived the restart.
    """
    records = build_records(snapshot)
    out: RecordMap = {}
    for (entity, key_json), fields in records.items():
        trimmed = dict(fields)
        if entity == "catalog_nodes":
            for path in list(trimmed):
                top = path.split(".")[0].lower()
                if top in ("address", "taggedaddresses", "meta", "modifyindex", "createindex", "id"):
                    del trimmed[path]
        elif entity == "catalog_services" and isinstance(trimmed.get("Value"), list):
            # Upstream serializes catalog service tag sets in nondeterministic
            # order across restarts; compare as a sorted set here only.
            trimmed["Value"] = sorted(trimmed["Value"], key=lambda x: str(x))
        out[(entity, key_json)] = trimmed
    return out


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
                    "label": field_label(path),
                })
            elif l_val != r_fields[path]:
                counts["FIELD_DIFF"] += 1
                rows.append({
                    "entity": entity, "key": key_json, "field": path,
                    "verdict": "FIELD_DIFF",
                    "baseline": compact(l_val), "combo": compact(r_fields[path]),
                    "label": field_label(path),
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
                    "label": field_label(path),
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
    rows, _ = diff_records(
        canonical_restart_records(pre), canonical_restart_records(post), PERSISTED_ENTITIES
    )
    return ("OK" if not rows else "DIFF"), len(rows)


def analyze(run_dir: Path, acl: str, combo: str) -> dict[str, int]:
    out_dir = run_dir / acl / combo / "state"
    out_dir.mkdir(parents=True, exist_ok=True)
    base_pre = load_snapshot(run_dir / acl / "baseline" / "state" / "pre.json")
    combo_pre = load_snapshot(run_dir / acl / combo / "state" / "pre.json")
    base_post = load_snapshot(run_dir / acl / "baseline" / "state" / "post.json")
    combo_post = load_snapshot(run_dir / acl / combo / "state" / "post.json")

    left_records = build_records(base_pre)
    right_records = build_records(combo_pre)
    rows, counts = diff_records(left_records, right_records)
    write_tsv(out_dir / "state-diff.tsv", rows)
    with (out_dir / "state-diff.jsonl").open("w") as handle:
        for row in rows:
            handle.write(json.dumps(row, sort_keys=True, default=str) + "\n")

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
        f"acl={acl}",
        f"combo={combo}",
        f"STATE_HEALTH={state_health}",
        f"BASELINE_PROBE_HEALTH={base_health}",
        f"COMBO_PROBE_HEALTH={combo_health}",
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
    run_dir, acl_combo = Path(argv[1]), argv[2]
    parts = acl_combo.rsplit("-", 1)
    if len(parts) != 2 or parts[0] not in ("acl-off", "acl-on") or parts[1] != "batata":
        print(f"invalid acl-combo: {acl_combo}", file=sys.stderr)
        return 2
    acl, combo = parts
    counts = analyze(run_dir, acl, combo)
    summary = run_dir / acl / combo / "state" / "state-diff-summary.txt"
    for line in summary.read_text().splitlines():
        if line.startswith(("STATE_HEALTH=", "RESTART_CONSISTENCY_", "DEFECT_CANDIDATE=", "EXPECTED_SCHEMA_SKEW=")):
            print(f"[{acl_combo}] {line}")
    for key, val in sorted(counts.items()):
        print(f"{key}={val}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
