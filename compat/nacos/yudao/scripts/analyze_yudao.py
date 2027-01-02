#!/usr/bin/env python3
"""Post-hoc A/B analyzer for the yudao compatibility harness.

Collection (run_combo.sh) only writes raw evidence: proxy captures with monotonic
elapsed_ns, phase probe logs with TIMING lines, and batata_<batch> / nacos_<batch>
database files (or live databases). This tool does ALL interpretation and never
starts or modifies containers. It can be re-run any number of times when the
analyzer itself is fixed, without re-running the tests.

Usage:
    analyze_yudao.py <report_run_dir> [--batch <batch>] [--mode auto|live|file]
    analyze_yudao.py --self-test

Outputs (under <report_run_dir>/<combo>/):
    response-diff.* / capture-health.txt   from analyze_captures.py (Face A)
    latency-summary.tsv / latency.tsv      proxy monotonic p50/p90/max (advisory)
    timing-summary.tsv                     probe assertion ms (advisory)
    db-diff.tsv / db-diff-summary.txt      row-level seed + config table diff (Face B)
    root-cause-summary.txt                 LOGIC_DEFECT vs PERF_SUSPECT triage
"""
from __future__ import annotations

import argparse
import collections
import json
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "_shared"))
import capture_diff
import db_probe
from capture_diff import compact, percentile
from db_probe import ComposeDb

SCRIPTS = Path(__file__).resolve().parent
PLANES = ("yudao-http", "nacos-http", "sdk-grpc")
SEED_TABLES = ("users", "roles", "permissions", "tenant_info")
CONFIG_TABLES = ("config_info", "his_config_info", "config_info_gray", "config_tags_relation")
YUDAO_DATA_IDS = (
    "gateway-server-dev.yaml",
    "system-server-dev.yaml",
    "infra-server-dev.yaml",
)
# Upstream Nacos 3.3.2 auto-imports its AI seed zip (~2271 rows across
# agentspec__enc.* / skill_enc.* / skill_* groups plus nacos_internal). Those
# rows are documented by scripts/live_schema_diff.py as EXPECTED_AI_SEED_SKEW,
# not yudao evidence; exclude by group and data-id prefix on config tables.
AI_SEED_GROUP_PREFIXES = ("agentspec__enc.", "skill_enc.", "skill_", "nacos_internal")
AI_SEED_DATA_PREFIXES = ("nacos.ai.", "agentspec__enc.", "nacos_internal")
DYNAMIC_COLUMNS = frozenset({
    "gmt_create", "gmt_modified", "create_time", "modify_time",
    "last_modified", "modify_date", "create_date",
})
# Generated auto-increment columns. Upstream AI seed rows push upstream IDs
# high (e.g. 1212 vs batata 1) while the semantic payload is identical; this
# follows compat/_shared/storage_diff.py --align-generated.
GENERATED_COLUMNS = {
    "config_info": ("id",),
    "his_config_info": ("id", "nid"),
    "config_tags_relation": ("id", "tid"),
}
# Business keys for exact row alignment; tables without a stable key are
# compared as normalized multisets to avoid generated-ID skew.
TABLE_KEYS = {
    "config_info": ("data_id", "group_id", "tenant_id"),
    "his_config_info": None,
    "config_info_gray": ("data_id", "group_id", "tenant_id", "gray_name"),
    "config_tags_relation": None,
    "tenant_info": ("tenant_id",),
    "users": ("username",),
    "roles": ("role", "username"),
    "permissions": ("role", "resource", "action"),
}


def load_jsonl(path: Path) -> list[dict[str, Any]]:
    out: list[dict[str, Any]] = []
    if not path.exists():
        return out
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            obj = json.loads(line)
        except ValueError:
            continue
        if isinstance(obj, dict):
            out.append(obj)
    return out


def query_keys(rec: dict[str, Any]) -> str:
    q = rec.get("query")
    if isinstance(q, dict) and q:
        return ",".join(sorted(str(k).lower() for k in q))
    raw = rec.get("query_raw") or ""
    if raw:
        return ",".join(sorted(p.split("=", 1)[0].lower() for p in raw.split("&") if p))
    return ""


def exchange_key(rec: dict[str, Any], decoded_type: str = "") -> str:
    plane = rec.get("plane") or ""
    if plane == "SDK_GRPC" or plane == "sdk-grpc":
        # Exchange identity is the decoded Payload type (same convention as
        # compat/nacos/sdk-diff/scripts/analyze.py), never the response shape.
        typ = decoded_type or rec.get("type") or ""
        return f"sdk-grpc|{typ}"
    method = rec.get("method") or ""
    path = rec.get("path") or ""
    return f"{plane}|{method} {path}|q={query_keys(rec)}"


def decoded_types(report_dir: Path) -> dict[int, str]:
    """Map raw capture seq -> decoded Payload type (if analyze_captures ran)."""
    out: dict[int, str] = {}
    for rec in load_jsonl(report_dir / "decoded" / "sdk-grpc.jsonl"):
        seq = rec.get("seq")
        typ = rec.get("type") or rec.get("payload_type")
        if seq is not None and typ:
            out[int(seq)] = str(typ)
    return out


def pair_latency(captures_dir: Path, decoded: dict[int, str] | None = None) -> dict[str, list[float]]:
    """Pair C2S/S2C by monotonic elapsed_ns and return per-exchange ms samples."""
    decoded = decoded or {}
    out: dict[str, list[float]] = collections.defaultdict(list)
    for plane in PLANES:
        recs = load_jsonl(captures_dir / f"{plane}.jsonl")
        recs.sort(key=lambda r: int(r.get("seq") or 0))
        pending: dict[str, list[float]] = collections.defaultdict(list)
        for rec in recs:
            en = rec.get("elapsed_ns")
            if en is None:
                continue
            en = float(en)
            direction = rec.get("direction")
            key = exchange_key(rec, decoded.get(int(rec.get("seq") or 0), ""))
            if direction == "C2S":
                pending[key].append(en)
            elif direction == "S2C":
                # Choose the nearest pending request with the same exchange key;
                # fall back to any pending request on this plane for HTTP where
                # query normalization can differ slightly between C2S and S2C.
                candidates = pending.get(key) or []
                if not candidates and plane != "sdk-grpc":
                    # HTTP S2C records have no request path; fall back to the
                    # earliest pending request on the same plane and adopt its
                    # exchange key so requests are not collapsed into one bucket.
                    for k, vals in pending.items():
                        if k.startswith(plane + "|") and vals:
                            candidates = [vals.pop(0)]
                            key = k
                            break
                if not candidates:
                    continue
                start = min(candidates, key=lambda s: abs(en - s))
                candidates.remove(start)
                delta_ms = (en - start) / 1e6
                if 0 <= delta_ms < 60000:
                    out[key].append(delta_ms)
    return dict(out)


def write_latency(report_root: Path, combos: list[str],
                  baseline_combo: str = "baseline") -> dict[str, Any]:
    """Write latency-summary.tsv with the same header as sdk-diff analyzers."""
    base = pair_latency(report_root / baseline_combo / "captures",
                        decoded_types(report_root / baseline_combo))
    header = ["plane\texchange\tbaseline_count\tbaseline_p50_ms\tbaseline_p90_ms\tbaseline_max_ms"
              "\tcombo_count\tcombo_p50_ms\tcombo_p90_ms\tcombo_max_ms"]
    perf_suspect: list[dict[str, Any]] = []
    paired = 0
    for combo in combos:
        cdir = report_root / combo
        cbase = pair_latency(cdir / "captures", decoded_types(cdir))
        rows = list(header)
        samples = ["plane\texchange\tside\tms"]
        for key in sorted(set(base) & set(cbase)):
            paired += 1
            bv, cv = base[key], cbase[key]
            plane = key.split("|", 1)[0]
            rows.append("\t".join([
                plane, key, str(len(bv)), f"{percentile(bv, .5):.2f}",
                f"{percentile(bv, .9):.2f}", f"{percentile(bv, 1):.2f}",
                str(len(cv)), f"{percentile(cv, .5):.2f}",
                f"{percentile(cv, .9):.2f}", f"{percentile(cv, 1):.2f}",
            ]))
            for v in bv:
                samples.append(f"{plane}\t{key}\tbaseline\t{v:.2f}")
            for v in cv:
                samples.append(f"{plane}\t{key}\t{combo}\t{v:.2f}")
            bp, cp = percentile(bv, .5), percentile(cv, .5)
            if bp > 1.0 and cp > bp * 1.5:
                perf_suspect.append({
                    "combo": combo, "plane": plane, "exchange": key,
                    "baseline_p50_ms": round(bp, 2), "combo_p50_ms": round(cp, 2),
                    "ratio": round(cp / bp, 2),
                })
        (cdir / "latency.tsv").write_text("\n".join(samples[1:]) + "\n", encoding="utf-8")
        (cdir / "latency-summary.tsv").write_text("\n".join(rows) + "\n", encoding="utf-8")
    return {"paired_exchanges": paired, "perf_suspect": perf_suspect}


def write_timing(report_root: Path, combos: list[str],
                 baseline_combo: str = "baseline") -> int:
    """Aggregate probe TIMING lines, paired by assertion name on PASS both sides."""
    def read_phase(combo: str) -> dict[str, int]:
        out: dict[str, int] = {}
        for phase in (1, 2, 3):
            p = report_root / combo / f"phase{phase}.txt"
            if not p.exists():
                continue
            for line in p.read_text(encoding="utf-8", errors="replace").splitlines():
                parts = line.split("|")
                if len(parts) == 4 and parts[0] == "TIMING" and parts[3] == "PASS":
                    try:
                        out[f"phase{phase}.{parts[1]}"] = int(parts[2])
                    except ValueError:
                        pass
        return out

    b = read_phase(baseline_combo)
    count = 0
    for combo in combos:
        c = read_phase(combo)
        lines = ["phase\tassertion\tbaseline_ms\tcombo_ms\tdelta_ms"]
        for name in sorted(set(b) & set(c)):
            lines.append(f"{name.split('.', 1)[0]}\t{name.split('.', 1)[1]}\t{b[name]}\t{c[name]}\t{c[name] - b[name]}")
            count += 1
        (report_root / combo / "timing-summary.tsv").write_text("\n".join(lines) + "\n", encoding="utf-8")
    return count


def in_config_scope(table: str, row: dict[str, Any]) -> bool:
    if table not in CONFIG_TABLES:
        return True
    data_id = str(row.get("data_id") or "")
    group_id = str(row.get("group_id") or "")
    if group_id == "nacos_internal" or group_id.startswith(AI_SEED_GROUP_PREFIXES):
        return False
    if data_id.startswith(AI_SEED_DATA_PREFIXES):
        return False
    # Keep all non-AI-seed config rows so genuine storage divergence is not
    # hidden behind an over-narrow Data-ID whitelist.
    return True


# Fixed-width CHAR columns whose trailing padding differs between dialects
# (upstream PG 'I         ' vs MySQL/batata 'I'). Only these columns are
# stripped; content/md5/ext_info and all other semantic strings are untouched.
CHAR_PAD_COLUMNS = frozenset({"op_type"})


def normalize_row(table: str, row: dict[str, Any]) -> dict[str, Any]:
    """Normalize only provably non-semantic storage differences.

    - dynamic timestamps and generated auto-increment IDs;
    - NULL vs empty string on optional columns (upstream MySQL/PG store NULL,
      batata stores '' for c_desc/c_schema/c_use/effect/src_user/gray_name);
    - fixed-width CHAR padding on CHAR_PAD_COLUMNS only.
    Semantic fields (content, md5, data_id, group_id, tenant_id, op_type value,
    ext_info, publish_type, src_ip) are never normalized away.
    """
    generated = set(GENERATED_COLUMNS.get(table, ()))
    out: dict[str, Any] = {}
    for k, v in row.items():
        if k in DYNAMIC_COLUMNS or k in generated:
            continue
        if v is None or v == "":
            v = ""
        elif isinstance(v, str) and k in CHAR_PAD_COLUMNS:
            v = v.strip()
        out[k] = v
    return out


def row_key(table: str, row: dict[str, Any]) -> str:
    cols = TABLE_KEYS.get(table)
    if cols:
        return json.dumps([normalize_row(table, row).get(c) for c in cols],
                          sort_keys=True, default=str)
    return json.dumps(normalize_row(table, row), sort_keys=True, default=str)


def canonical(table: str, rows: list[dict[str, Any]]) -> dict[str, dict[str, Any]]:
    """Map business key -> canonical row for rows inside scope."""
    out: dict[str, dict[str, Any]] = {}
    for row in rows:
        if not in_config_scope(table, row):
            continue
        out[row_key(table, row)] = normalize_row(table, row)
    return out


def canonical_multiset(table: str, rows: list[dict[str, Any]]) -> collections.Counter[str]:
    """Preserve duplicate-row cardinality for tables without a stable business key."""
    return collections.Counter(
        json.dumps(normalize_row(table, row), sort_keys=True, default=str)
        for row in rows if in_config_scope(table, row)
    )


def diff_snapshot(base_snap: dict[str, Any], combo_snap: dict[str, Any]) -> dict[str, Any]:
    per_table: list[dict[str, Any]] = []
    field_diffs: list[str] = []
    for table in db_probe.TABLES:
        b_rows = base_snap.get("tables", {}).get(table, [])
        c_rows = combo_snap.get("tables", {}).get(table, [])
        if TABLE_KEYS.get(table) is None:
            # Multiset comparison: identical duplicate rows must not collapse.
            b_ms, c_ms = canonical_multiset(table, b_rows), canonical_multiset(table, c_rows)
            only_b, only_c = sum((b_ms - c_ms).values()), sum((c_ms - b_ms).values())
            for line in list((b_ms - c_ms).elements())[:10]:
                field_diffs.append(f"{table}\t<row>\t<row_only_baseline>\t{line[:120]}\t")
            for line in list((c_ms - b_ms).elements())[:10]:
                field_diffs.append(f"{table}\t<row>\t<row_only_combo>\t\t{line[:120]}")
            per_table.append({
                "table": table,
                "group": "seed" if table in SEED_TABLES else "config",
                "verdict": "MATCH" if not only_b and not only_c else "DIFF",
                "baseline_rows": sum(b_ms.values()), "combo_rows": sum(c_ms.values()),
                "baseline_only": only_b, "combo_only": only_c,
                "field_changed": 0,
            })
            continue
        b = canonical(table, b_rows)
        c = canonical(table, c_rows)
        bk, ck = set(b), set(c)
        shared = sorted(bk & ck)
        changed = [k for k in shared if b[k] != c[k]]
        for k in changed[:10]:
            for field in sorted(set(b[k]) | set(c[k])):
                if b[k].get(field) != c[k].get(field):
                    field_diffs.append(
                        f"{table}\t{k}\t{field}\t{str(b[k].get(field))[:120]}\t{str(c[k].get(field))[:120]}"
                    )
        for k in sorted(bk - ck)[:5]:
            field_diffs.append(f"{table}\t{k}\t<row_only_baseline>\t{compact(b[k])[:120]}\t")
        for k in sorted(ck - bk)[:5]:
            field_diffs.append(f"{table}\t{k}\t<row_only_combo>\t\t{compact(c[k])[:120]}")
        verdict = "MATCH" if not (bk - ck) and not (ck - bk) and not changed else "DIFF"
        per_table.append({
            "table": table,
            "group": "seed" if table in SEED_TABLES else "config",
            "verdict": verdict,
            "baseline_rows": len(b), "combo_rows": len(c),
            "baseline_only": len(bk - ck), "combo_only": len(ck - bk),
            "field_changed": len(changed),
        })
    return {"tables": per_table, "field_diffs": field_diffs}


def write_db_diff(report_root: Path, combos: list[str], mode: str,
                  baseline_combo: str = "baseline") -> dict[str, Any]:
    base_manifest = json.loads((report_root / baseline_combo / "manifest.json").read_text())
    base_snap = load_snapshot(report_root / baseline_combo, base_manifest, mode)
    out: dict[str, Any] = {"mode": mode, "baseline_available": base_snap is not None,
                           "combos": {}, "field_diffs": []}
    if base_snap is None:
        return out
    for combo in combos:
        cdir = report_root / combo
        manifest = json.loads((cdir / "manifest.json").read_text())
        csnap = load_snapshot(cdir, manifest, mode)
        if csnap is None:
            out["combos"][combo] = {"verdict": "INCOMPLETE"}
            continue
        # Fail closed on cross-dialect pairing: comparing MySQL rows against
        # PostgreSQL rows would fabricate spurious field differences.
        if base_snap.get("dialect") != csnap.get("dialect"):
            out["combos"][combo] = {"verdict": "DIALECT_MISMATCH"}
            (cdir / "db-diff-summary.txt").write_text(
                f"DB_DIFF_MODE={mode}\n"
                f"BASELINE_DB={base_snap['db_name']} ({base_snap['dialect']})\n"
                f"COMBO_DB={csnap['db_name']} ({csnap['dialect']})\n"
                "DB_DIFF=DIALECT_MISMATCH\n"
                "  Use --baseline-combo matching the combo's dialect.\n",
                encoding="utf-8",
            )
            continue
        d = diff_snapshot(base_snap, csnap)
        out["combos"][combo] = d
        out["field_diffs"].extend([f"{combo}\t{line}" for line in d["field_diffs"]])
        lines = ["table\tgroup\tverdict\tbaseline_rows\tcombo_rows\tbaseline_only\tcombo_only\tfield_changed"]
        for t in d["tables"]:
            lines.append("\t".join(str(t[k]) for k in
                                   ("table", "group", "verdict", "baseline_rows", "combo_rows",
                                    "baseline_only", "combo_only", "field_changed")))
        (cdir / "db-diff.tsv").write_text("\n".join(lines) + "\n", encoding="utf-8")
        field_lines = ["combo\ttable\tkey\tfield\tbaseline\tcombo"]
        field_lines.extend(f"{combo}\t{line}" for line in d["field_diffs"])
        (cdir / "db-field-diff.tsv").write_text("\n".join(field_lines) + "\n", encoding="utf-8")
        summary = [
            f"DB_DIFF_MODE={mode}",
            f"BASELINE_DB={base_snap['db_name']} ({base_snap['dialect']})",
            f"COMBO_DB={csnap['db_name']} ({csnap['dialect']})",
            f"SEED_TABLES={','.join(SEED_TABLES)}",
            f"CONFIG_TABLES={','.join(CONFIG_TABLES)}",
            f"DB_DIFF={'MATCH' if all(t['verdict'] == 'MATCH' for t in d['tables']) else 'DIFF'}",
        ]
        for t in d["tables"]:
            summary.append(
                f"  {t['group']}:{t['table']}\t{t['verdict']}\t"
                f"base={t['baseline_rows']} combo={t['combo_rows']} "
                f"only_base={t['baseline_only']} only_combo={t['combo_only']} "
                f"field_changed={t['field_changed']}"
            )
        (cdir / "db-diff-summary.txt").write_text("\n".join(summary) + "\n", encoding="utf-8")
    return out


def load_snapshot(cdir: Path, manifest: dict[str, Any], mode: str) -> dict[str, Any] | None:
    if mode in ("file", "auto"):
        p = cdir / "db" / "snapshot.json"
        if p.exists():
            return json.loads(p.read_text(encoding="utf-8"))
        if mode == "file":
            return None
    if mode in ("live", "auto"):
        run_dir = manifest.get("run_dir")
        if not run_dir or manifest.get("db_mode") != "external":
            return None
        compose_file = Path(run_dir) / "compose.yml"
        compose_env = Path(run_dir) / "compose.env"
        if not compose_file.exists() or not compose_env.exists():
            return None
        try:
            db = ComposeDb(compose_file, compose_env, manifest["db_service"],
                           manifest["db_dialect"], manifest["db_name"],
                           kind=manifest.get("db_kind"))
            return db.snapshot()
        except Exception as exc:  # live DB unavailable; file mode still works
            print(f"[live] {manifest.get('combo')}: {exc}", file=sys.stderr)
            return None
    return None


def run_response_diff(report_root: Path, combo: str,
                      baseline_combo: str = "baseline") -> None:
    script = SCRIPTS / "analyze_captures.py"
    if not script.exists():
        return
    try:
        subprocess.run([sys.executable, str(script), str(report_root), combo, baseline_combo],
                       capture_output=True, text=True, check=False)
    except OSError as exc:
        print(f"[response-diff] {combo}: {exc}", file=sys.stderr)


def capture_health(report_root: Path, combos: list[str] | None = None,
                   baseline_combo: str = "baseline") -> dict[str, str]:
    """Derive capture health from freshly written capture-health.txt / raw gRPC counts.

    Only the selected combos are reported; unrelated batch directories in the
    same report root cannot leak into the health summary.
    """
    out: dict[str, str] = {}
    base = len(load_jsonl(report_root / baseline_combo / "captures" / "sdk-grpc.jsonl"))
    names = (baseline_combo,) + tuple(combos or ())
    for combo in names:
        cdir = report_root / combo
        if not (cdir / "manifest.json").exists():
            continue
        health = cdir / "capture-health.txt"
        if health.exists():
            for line in health.read_text(encoding="utf-8", errors="replace").splitlines():
                if line.startswith("CAPTURE_HEALTH="):
                    out[combo] = line.split("=", 1)[1].strip()
                    break
        if combo not in out:
            c = len(load_jsonl(cdir / "captures" / "sdk-grpc.jsonl"))
            out[combo] = "INCOMPLETE" if base == 0 or c == 0 else "OK"
    return out


def write_root_cause(report_root: Path, combos: list[str], latency: dict[str, Any],
                     db: dict[str, Any], health: dict[str, str]) -> None:
    for combo in combos:
        lines = [f"combo={combo}", f"CAPTURE_HEALTH={health.get(combo, 'INCOMPLETE')}"]
        d = db["combos"].get(combo, {})
        if "verdict" in d:
            lines.append(f"DB_DIFF={d['verdict']}")
        elif d:
            lines.append("DB_DIFF=" + ("MATCH" if all(t["verdict"] == "MATCH" for t in d["tables"]) else "DIFF"))
        else:
            lines.append("DB_DIFF=UNAVAILABLE")
        resp = report_root / combo / "response-diff-summary.txt"
        resp_mismatch = False
        if resp.exists():
            for line in resp.read_text(encoding="utf-8", errors="replace").splitlines():
                if line.startswith("MISMATCH="):
                    lines.append("RESPONSE_" + line.strip())
                    try:
                        resp_mismatch = int(line.split("=", 1)[1]) > 0
                    except ValueError:
                        resp_mismatch = True
                    break
        suspects = [s for s in latency["perf_suspect"] if s["combo"] == combo]
        db_diff = "DB_DIFF=DIFF" in lines
        incomplete = (health.get(combo) == "INCOMPLETE"
                      or "DB_DIFF=UNAVAILABLE" in lines
                      or "DB_DIFF=DIALECT_MISMATCH" in lines)
        if db_diff or resp_mismatch:
            lines.append("TRIAGE=LOGIC_DEFECT_CANDIDATE")
            lines.append("  Response or persisted-state divergence takes priority over latency.")
            lines.append("  Root cause must be derived from source + storage, not blamed on perf.")
        elif suspects:
            lines.append("TRIAGE=PERF_SUSPECT")
            lines.append("  Response + storage match; latency ratio > 1.5 on at least one paired exchange.")
            lines.append("  Advisory only: confirm with a same-session A/B before calling it a perf defect.")
        elif incomplete:
            lines.append("TRIAGE=INCOMPLETE_EVIDENCE")
            lines.append("  Missing capture plane or DB snapshot; absence of differences is not parity.")
        else:
            lines.append("TRIAGE=NO_DIVERGENCE")
        for s in suspects[:5]:
            lines.append(f"  PERF_SUSPECT {s['plane']} {s['exchange']} "
                         f"baseline_p50={s['baseline_p50_ms']}ms combo_p50={s['combo_p50_ms']}ms "
                         f"ratio={s['ratio']}")
        (report_root / combo / "root-cause-summary.txt").write_text(
            "\n".join(lines) + "\n", encoding="utf-8"
        )


def self_test() -> int:
    """Hermetic fixtures + mutants: every injected divergence must be caught."""
    with tempfile.TemporaryDirectory(prefix="ydc-analyze-selftest-") as td:
        root = Path(td)
        base = root / "baseline"
        combo = root / "standalone-mysql"
        for d in (base, combo):
            (d / "captures").mkdir(parents=True)
            (d / "db").mkdir(parents=True)
            (d / "manifest.json").write_text(json.dumps({
                "combo": d.name, "batch_id": "b1", "db_mode": "external",
                "db_service": "batadb-mysql", "db_dialect": "mysql",
                "db_name": "batata_b1", "run_dir": str(d),
            }))
        seed_rows = {
            "users": [{"username": "nacos", "password": "x", "gmt_create": "t1"}],
            "roles": [{"role": "ROLE_ADMIN", "username": "nacos"}],
            "permissions": [{"role": "ROLE_ADMIN", "resource": "*:*:*", "action": "RW"}],
            "tenant_info": [{"tenant_id": "public", "name": "Public"}],
            "config_info": [{"id": 1212, "c_desc": None,
                             "data_id": "gateway-server-dev.yaml", "group_id": "DEFAULT_GROUP",
                             "tenant_id": "public", "content": "compat:\n  marker: v1"}],
            "his_config_info": [{"id": 0, "nid": 74, "op_type": "I  ", "src_user": None,
                                 "data_id": "gateway-server-dev.yaml", "content": "v1"}],
            "config_info_gray": [], "config_tags_relation": [],
        }
        bsnap = {"dialect": "mysql", "db_name": "nacos_b1", "tables": json.loads(json.dumps(seed_rows))}
        csnap = json.loads(json.dumps(bsnap))
        csnap["db_name"] = "batata_b1"
        # Combo side uses generated IDs starting at 1, NULL -> '' and no CHAR padding.
        csnap["tables"]["config_info"][0]["id"] = 1
        csnap["tables"]["config_info"][0]["c_desc"] = ""
        csnap["tables"]["his_config_info"][0]["id"] = 1
        csnap["tables"]["his_config_info"][0]["nid"] = 1
        csnap["tables"]["his_config_info"][0]["op_type"] = "I"
        csnap["tables"]["his_config_info"][0]["src_user"] = ""

        def write_snaps() -> None:
            (base / "db" / "snapshot.json").write_text(json.dumps(bsnap))
            (combo / "db" / "snapshot.json").write_text(json.dumps(csnap))

        def write_captures(scale: float = 1.0, grpc: bool = True) -> None:
            for d, is_base in ((base, True), (combo, False)):
                mult = 1.0 if is_base else scale
                lines = []
                seq = 0
                for plane in ("nacos-http", "sdk-grpc"):
                    if plane == "sdk-grpc" and not (grpc if is_base else True):
                        (d / "captures" / f"{plane}.jsonl").write_text("")
                        continue
                    seq += 1
                    lines.append(json.dumps({"seq": seq, "ts_ns": 1000, "elapsed_ns": 1000000,
                                             "direction": "C2S", "plane": plane,
                                             "method": "GET", "path": "/nacos/v2/cs/config"}))
                    seq += 1
                    lines.append(json.dumps({"seq": seq, "ts_ns": 1000 + int(10000000 * mult),
                                             "elapsed_ns": 1000000 + int(10000000 * mult),
                                             "direction": "S2C", "plane": plane,
                                             "status": 200}))
                (d / "captures" / "nacos-http.jsonl").write_text("\n".join(
                    [l for l in lines if '"nacos-http"' in l]) + "\n")
                (d / "captures" / "sdk-grpc.jsonl").write_text("\n".join(
                    [l for l in lines if '"sdk-grpc"' in l]) + "\n")

        # Baseline: identical fixtures -> MATCH, no perf suspect
        write_snaps(); write_captures()
        d = write_db_diff(root, [combo.name], "file")
        lat = write_latency(root, [combo.name])
        assert all(t["verdict"] == "MATCH" for t in d["combos"][combo.name]["tables"]), d
        assert not lat["perf_suspect"], lat
        assert lat["paired_exchanges"] == 2, lat

        # Mutant 1: seed-table password divergence (ignore gmt_create dynamic col)
        csnap["tables"]["users"][0]["password"] = "mutant"
        write_snaps()
        d = write_db_diff(root, [combo.name], "file")
        users = next(t for t in d["combos"][combo.name]["tables"] if t["table"] == "users")
        assert users["verdict"] == "DIFF" and users["field_changed"] == 1, users
        assert any("password" in line for line in d["field_diffs"]), d["field_diffs"]
        # Dynamic timestamp change alone must stay MATCH
        csnap["tables"]["users"][0]["password"] = "x"
        csnap["tables"]["users"][0]["gmt_create"] = "t2"
        write_snaps()
        d = write_db_diff(root, [combo.name], "file")
        assert all(t["verdict"] == "MATCH" for t in d["combos"][combo.name]["tables"]), d

        # Mutant 2: extra permissions row -> ROW_ONLY
        csnap["tables"]["permissions"].append({"role": "ROLE_ADMIN", "resource": "extra", "action": "R"})
        write_snaps()
        d = write_db_diff(root, [combo.name], "file")
        perms = next(t for t in d["combos"][combo.name]["tables"] if t["table"] == "permissions")
        assert perms["combo_only"] == 1, perms

        # Mutant 3: inflated latency with clean storage -> PERF_SUSPECT
        csnap["tables"]["permissions"].pop(); write_snaps(); write_captures(scale=3.0)
        d = write_db_diff(root, [combo.name], "file")
        assert all(t["verdict"] == "MATCH" for t in d["combos"][combo.name]["tables"]), d
        lat = write_latency(root, [combo.name])
        assert len(lat["perf_suspect"]) >= 1, lat
        write_root_cause(root, [combo.name], lat, d, capture_health(root, [combo.name]))
        triage = (combo / "root-cause-summary.txt").read_text()
        assert "TRIAGE=PERF_SUSPECT" in triage, triage

        # Mutant 4: storage divergence + inflated latency -> LOGIC_DEFECT_CANDIDATE
        csnap["tables"]["config_info"][0]["content"] = "compat:\n  marker: mutant"
        write_snaps(); write_root_cause(root, [combo.name], lat,
                                       write_db_diff(root, [combo.name], "file"), capture_health(root, [combo.name]))
        assert "TRIAGE=LOGIC_DEFECT_CANDIDATE" in (combo / "root-cause-summary.txt").read_text()

        # Mutant 5: empty baseline gRPC capture -> CAPTURE_HEALTH=INCOMPLETE
        csnap["tables"]["config_info"][0]["content"] = "compat:\n  marker: v1"
        write_snaps(); write_captures(grpc=False)
        assert capture_health(root, [combo.name])[combo.name] == "INCOMPLETE"
        write_root_cause(root, [combo.name], write_latency(root, [combo.name]),
                         write_db_diff(root, [combo.name], "file"), capture_health(root, [combo.name]))
        assert "CAPTURE_HEALTH=INCOMPLETE" in (combo / "root-cause-summary.txt").read_text()

        # Mutant 6: upstream AI-seed noise (both data-id and group prefixes)
        # is excluded, not reported as a storage defect.
        bsnap["tables"]["config_info"].extend([
            {"data_id": "nacos.ai.example", "group_id": "DEFAULT_GROUP",
             "tenant_id": "public", "content": "seed"},
            {"data_id": "manifest.json", "group_id": "agentspec__enc.academic__enc.0.0.1",
             "tenant_id": "public", "content": "seed"},
            {"data_id": "SKILL.md", "group_id": "skill_enc.claude_api__enc.0.0.1",
             "tenant_id": "public", "content": "seed"},
        ])
        bsnap["tables"]["his_config_info"].append(
            {"data_id": "SKILL.md", "group_id": "skill_claude-api", "content": "seed"}
        )
        write_snaps()
        d = write_db_diff(root, [combo.name], "file")
        assert all(t["verdict"] == "MATCH" for t in d["combos"][combo.name]["tables"]), d

        # Mutant 7: semantic config content divergence must still be caught
        csnap["tables"]["config_info"][0]["content"] = "compat:\n  marker: semantic_mutant"
        write_snaps()
        d = write_db_diff(root, [combo.name], "file")
        cfg = next(t for t in d["combos"][combo.name]["tables"] if t["table"] == "config_info")
        assert cfg["verdict"] == "DIFF" and cfg["field_changed"] == 1, cfg
        assert any("semantic_mutant" in line for line in d["field_diffs"]), d["field_diffs"]

        # Mutant 8: trailing whitespace in semantic content must NOT be stripped
        csnap["tables"]["config_info"][0]["content"] = "compat:\n  marker: v1 "
        write_snaps()
        d = write_db_diff(root, [combo.name], "file")
        cfg = next(t for t in d["combos"][combo.name]["tables"] if t["table"] == "config_info")
        assert cfg["verdict"] == "DIFF" and cfg["field_changed"] == 1, cfg

        # Mutant 9: extra duplicate row in a keyless table must be caught
        csnap["tables"]["config_info"][0]["content"] = "compat:\n  marker: v1"
        csnap["tables"]["his_config_info"].append(json.loads(
            json.dumps(csnap["tables"]["his_config_info"][0])
        ))
        write_snaps()
        d = write_db_diff(root, [combo.name], "file")
        his = next(t for t in d["combos"][combo.name]["tables"] if t["table"] == "his_config_info")
        assert his["verdict"] == "DIFF" and his["combo_only"] == 1, his

        # Mutant 10: cross-dialect pairing must fail closed, not fabricate diffs
        csnap["tables"]["his_config_info"].pop()
        csnap["dialect"] = "postgres"
        write_snaps()
        d = write_db_diff(root, [combo.name], "file")
        assert d["combos"][combo.name]["verdict"] == "DIALECT_MISMATCH", d
        summary = (combo / "db-diff-summary.txt").read_text()
        assert "DB_DIFF=DIALECT_MISMATCH" in summary, summary
    print("SELF_TEST_PASS mutants=10")
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("report_run_dir", nargs="?", help="reports/compat-yudao/<run>")
    ap.add_argument("--batch", help="only analyze combos with this batch_id")
    ap.add_argument("--baseline-combo", default="baseline",
                    help="baseline combo to compare against (e.g. baseline-mysql)")
    ap.add_argument("--mode", choices=("auto", "live", "file"), default="auto")
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args(argv)
    if args.self_test:
        return self_test()
    if not args.report_run_dir:
        ap.error("report_run_dir is required")
    root = Path(args.report_run_dir).resolve()
    if not root.exists():
        print(f"missing report dir: {root}", file=sys.stderr)
        return 2
    combos = []
    for d in sorted(root.iterdir()):
        if not d.is_dir() or not (d / "manifest.json").exists():
            continue
        if d.name == args.baseline_combo:
            continue
        manifest = json.loads((d / "manifest.json").read_text())
        if args.batch and manifest.get("batch_id") != args.batch:
            continue
        combos.append(d.name)
    if not combos:
        print(f"no matching combo manifests under {root}", file=sys.stderr)
        return 1
    print(f"[analyze] combos={combos} baseline={args.baseline_combo} mode={args.mode}")
    for combo in combos:
        run_response_diff(root, combo, args.baseline_combo)
    health = capture_health(root, combos, args.baseline_combo)
    latency = write_latency(root, combos, args.baseline_combo)
    timing_count = write_timing(root, combos, args.baseline_combo)
    db = write_db_diff(root, combos, args.mode, args.baseline_combo)
    write_root_cause(root, combos, latency, db, health)
    print(f"[analyze] paired_exchanges={latency['paired_exchanges']} "
          f"timing_pairs={timing_count} perf_suspect={len(latency['perf_suspect'])} "
          f"capture_health={health}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
