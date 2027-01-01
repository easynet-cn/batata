#!/usr/bin/env python3
"""Advisory comparison of *deployed* databases (table count, structure, seed data).

This is the runtime counterpart of scripts/nacos_schema_diff.py. That gate parses
SeaORM migration DSL and pinned upstream DDL statically; this tool introspects
real MySQL / PostgreSQL containers after startup + migration + seed, and compares
what was actually created and populated.

Protocol-driven scope (decided with the project owner):

  nacos   mysql, postgresql   table count + column/index structure + seed rows
  apollo  mysql only          table count + mapped column/index structure + seed keys
  consul  none                in-memory/embedded store; explicit SKIP

Nacos structure findings reuse nacos_schema_diff's normalizer, comparator and
52-row divergence ledger, so the static gate and the live advisory can never
disagree about what counts as an accepted divergence. Apollo keeps its own
apollo_* table space (protocol compatibility, not DB drop-in); scripts/apollo_schema_diff.py
maps upstream ApolloConfigDB + ApolloPortalDB PascalCase tables/columns onto
 Batata's snake_case apollo_* schema and applies documented equivalence rules,
surfacing every other structural divergence as UNLEDGERED_ADVISORY. Seed key sets
are compared through an explicit upstream -> batata mapping.

The tool is strictly advisory: --advisory and --compare always exit 0. Only
--self-test (hermetic fixtures + mutants) and --capture (introspection failure)
can exit non-zero.

Usage:
  python3 scripts/live_schema_diff.py --self-test
  python3 scripts/live_schema_diff.py --capture --domain nacos --dialect mysql \
      --container <c> --database <db> --out /tmp/up-mysql.json
  python3 scripts/live_schema_diff.py --compare --domain nacos --dialect mysql \
      --upstream /tmp/up-mysql.json --batata /tmp/bt-mysql.json --out /tmp/report.md
  python3 scripts/live_schema_diff.py --advisory

--advisory reads pairs from LIVE_DB_PAIRS (semicolon-separated
  domain:dialect:up_container:up_db:bt_container:bt_db)
or from <repo>/data/live-db/pairs.txt, and writes reports to
<repo>/reports/compat/live-db/<timestamp>/. With no pairs configured it prints
an explicit SKIP line and exits 0 (check stage wiring stays lightweight).
"""
from __future__ import annotations

import argparse
import collections
import datetime as dt
import importlib.util
import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location(
    "nacos_schema_diff", ROOT / "scripts" / "nacos_schema_diff.py"
)
nsd = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(nsd)
_asd_spec = importlib.util.spec_from_file_location(
    "apollo_schema_diff", ROOT / "scripts" / "apollo_schema_diff.py"
)
asd = importlib.util.module_from_spec(_asd_spec)
_asd_spec.loader.exec_module(asd)
_ntc_spec = importlib.util.spec_from_file_location(
    "nacos_takeover_check", ROOT / "scripts" / "nacos_takeover_check.py"
)
ntc = importlib.util.module_from_spec(_ntc_spec)
_ntc_spec.loader.exec_module(ntc)

PAIRS_FILE = ROOT / "data" / "live-db" / "pairs.txt"
REPORT_ROOT = ROOT / "reports" / "compat" / "live-db"
NULL_SENTINEL = "<NULL>"

# Protocol scope. Anything outside this table is an explicit error/skip, never a
# silent comparison.
DOMAIN_SCOPES = {
    "nacos": ("mysql", "postgresql"),
    "apollo": ("mysql",),
    "consul": (),
}

# Whitelisted probe tables; never interpolated from user input into SQL.
NACOS_COUNT_TABLES = (
    "config_info", "config_info_gray", "his_config_info", "tenant_info",
    "users", "roles", "permissions", "ai_resource", "ai_resource_version",
    "ai_resource_task",
)
APOLLO_COUNT_TABLES = (
    "apollo_app", "apollo_namespace", "apollo_item", "apollo_release",
    "apollo_server_config", "apollo_users", "apollo_authorities", "apollo_role",
)
APOLLO_UPSTREAM_COUNT_TABLES = ("ServerConfig", "Users", "Authorities", "SystemRole", "App", "Namespace", "Item", "Release")

# Explicit seed key mapping: upstream (database, table, columns) -> batata table.
# Apollo wallets keep upstream names (App / ServerConfig / ...), Batata uses
# apollo_*, so this mapping is the only place where the two name spaces meet.
APOLLO_SEED_KEY_MAP = (
    ("ApolloConfigDB", "ServerConfig", "Key", "apollo_server_config", "key"),
    ("ApolloPortalDB", "ServerConfig", "Key", "apollo_server_config", "key"),
    ("ApolloPortalDB", "Users", "Username", "apollo_users", "username"),
    ("ApolloPortalDB", "Authorities", "Authority", "apollo_authorities", "authority"),
)

# Upstream Nacos 3.3.x bootstraps built-in config/AI assets from
# /home/nacos/data-seed/{skills-data.zip,agentspec-data.zip}. Those keys are
# expected seed skew, not a Batata defect (see compat/nacos/sdk-diff/README.md).
NACOS_AI_SEED_PATTERNS = ("nacos.ai.%", "agentspec__enc.%")
NACOS_INTERNAL_GROUP = "nacos_internal"


def _require_scope(domain: str, dialect: str) -> None:
    if domain not in DOMAIN_SCOPES:
        raise ValueError(f"unsupported domain: {domain}")
    if dialect not in DOMAIN_SCOPES[domain]:
        raise ValueError(f"domain {domain} does not support dialect {dialect}")


# ---------------------------------------------------------------------------
# introspection (podman exec -> normalized IR)
# ---------------------------------------------------------------------------
def _podman_exec(container: str, argv: list[str], env: dict[str, str] | None = None) -> str:
    cmd = ["podman", "exec"]
    for key, value in (env or {}).items():
        cmd += ["-e", f"{key}={value}"]
    cmd += [container] + argv
    proc = subprocess.run(cmd, capture_output=True, text=True)
    if proc.returncode != 0:
        raise RuntimeError(
            f"podman exec failed ({proc.returncode}): {' '.join(cmd)}: "
            + proc.stderr.strip()[:400]
        )
    return proc.stdout


def _rows(text: str) -> list[list[str]]:
    return [line.split("\t") for line in text.splitlines() if line.strip()]


def _mysql_cli(database: str, user: str, password: str) -> tuple[list[str], dict[str, str]]:
    return (
        ["mysql", "-uroot" if user == "root" else f"-u{user}", "-N", "-B", "-e"],
        {"MYSQL_PWD": password},
    )


def _pg_cli(database: str, user: str, password: str) -> tuple[list[str], dict[str, str]]:
    return (
        ["psql", "-U", user, "-d", database, "-At", "-F", "\t", "-c"],
        {"PGPASSWORD": password},
    )


def _mysql_query(container: str, database: str, sql: str,
                 user: str, password: str) -> list[list[str]]:
    base, env = _mysql_cli(database, user, password)
    return _rows(_podman_exec(container, base + [sql], env))


def _pg_query(container: str, database: str, sql: str,
              user: str, password: str) -> list[list[str]]:
    base, env = _pg_cli(database, user, password)
    return _rows(_podman_exec(container, base + [sql], env))


def pg_type_to_ir(data_type: str, udt_name: str, char_len: str, dt_prec: str) -> str:
    """Map information_schema types back onto the spelling used by the DSL IR."""
    raw = (data_type or "").lower()
    udt = (udt_name or "").lower()
    if raw == "character varying":
        return f"varchar({char_len})" if char_len != NULL_SENTINEL else "varchar"
    if raw == "character":
        return f"char({char_len})" if char_len != NULL_SENTINEL else "char"
    if raw == "timestamp without time zone":
        return f"timestamp({dt_prec or '6'})"
    if raw == "timestamp with time zone":
        return f"timestamptz({dt_prec or '6'})"
    if raw == "boolean":
        return "bool"
    if raw in ("smallint", "integer", "bigint", "text", "date", "time without time zone",
               "double precision", "real", "numeric", "bytea", "json", "jsonb", "uuid"):
        return raw
    return udt or raw


def _norm_pg_default(value: str) -> str | None:
    if value == NULL_SENTINEL:
        return None
    if value.startswith("nextval("):
        return None  # identity / serial is folded into the `auto` flag
    # PostgreSQL prints now() for DEFAULT CURRENT_TIMESTAMP; fold it so the two
    # sides speak the same canonical expression as norm_default().
    if re.fullmatch(r"now\(\)", value.strip(), re.I):
        return "CURRENT_TIMESTAMP"
    return re.sub(r"::[a-zA-Z0-9_ \[\]]+$", "", value.strip())


def mysql_snapshot_from_rows(table_rows, col_rows, idx_rows,
                             counts: dict[str, int] | None = None,
                             groups: dict | None = None,
                             key_sets: dict[str, list[str]] | None = None) -> dict:
    """Pure IR builder from MySQL information_schema rows (unit-testable)."""
    tables: dict[str, dict] = {}
    gaps: list[str] = []
    for row in table_rows:
        tables[row[0]] = {"cols": {}, "idx": []}
    for name, col, col_type, nullable, default, extra, col_key in col_rows:
        if name not in tables:
            gaps.append(f"column for unknown table {name}.{col}")
            continue
        auto = "auto_increment" in extra.lower()
        tables[name]["cols"][col] = {
            "typ": col_type,
            "unsigned": "unsigned" in col_type.lower(),
            "not_null": nullable.upper() == "NO",
            "default": None if default == NULL_SENTINEL else default,
            "pk": col_key.upper() == "PRI",
            "auto": auto,
        }
    by_index: dict[tuple[str, str], list[tuple[int, str]]] = collections.defaultdict(list)
    meta: dict[tuple[str, str], dict] = {}
    for name, index, non_unique, seq, col, sub_part in idx_rows:
        if name not in tables:
            gaps.append(f"index for unknown table {name}.{index}")
            continue
        if not col:
            gaps.append(f"functional index {name}.{index}")
            continue
        if sub_part:
            gaps.append(f"prefix index {name}.{index}({col}({sub_part}))")
        by_index[(name, index)].append(
            (int(seq) if seq and seq.isdigit() else 0,
             col + (f"({sub_part})" if sub_part else ""))
        )
        meta[(name, index)] = {"unique": non_unique == "0", "pk": index.upper() == "PRIMARY"}
    for (name, index), ordered in by_index.items():
        info = meta[(name, index)]
        tables[name]["idx"].append({
            "name": "<primary>" if info["pk"] else index,
            "cols": [col for _, col in sorted(ordered, key=lambda item: item[0])],
            "unique": info["unique"],
            "pk": info["pk"],
        })
    return _finalize_snapshot(tables, gaps, counts, groups, key_sets)


def postgres_snapshot_from_rows(table_rows, col_rows, idx_rows,
                                counts: dict[str, int] | None = None,
                                groups: dict | None = None,
                                key_sets: dict[str, list[str]] | None = None) -> dict:
    """Pure IR builder from PostgreSQL catalog rows (unit-testable)."""
    tables: dict[str, dict] = {}
    gaps: list[str] = []
    for row in table_rows:
        tables[row[0]] = {"cols": {}, "idx": []}
    for name, col, data_type, udt, char_len, dt_prec, nullable, default, identity in col_rows:
        if name not in tables:
            gaps.append(f"column for unknown table {name}.{col}")
            continue
        auto = identity.upper() == "YES" or default.strip().lower().startswith("nextval(")
        default = _norm_pg_default(default)
        tables[name]["cols"][col] = {
            "typ": pg_type_to_ir(data_type, udt, char_len, dt_prec),
            "unsigned": False,
            "not_null": nullable.upper() == "NO",
            "default": default,
            "pk": False,
            "auto": auto,
        }
    by_index: dict[tuple[str, str], list[str]] = collections.defaultdict(list)
    meta: dict[tuple[str, str], dict] = {}
    for name, index, unique, pk, col, ordinal in idx_rows:
        if name not in tables:
            gaps.append(f"index for unknown table {name}.{index}")
            continue
        if not col:
            gaps.append(f"functional index {name}.{index}")
            continue
        by_index[(name, index)].append(col)
        meta[(name, index)] = {"unique": unique.upper() in ("T", "TRUE", "1"),
                               "pk": pk.upper() in ("T", "TRUE", "1")}
    for (name, index), cols in by_index.items():
        info = meta[(name, index)]
        if info["pk"]:
            for col in cols:
                if col in tables[name]["cols"]:
                    tables[name]["cols"][col]["pk"] = True
        tables[name]["idx"].append({
            "name": "<primary>" if info["pk"] else index,
            "cols": cols,
            "unique": info["unique"] or info["pk"],
            "pk": info["pk"],
        })
    return _finalize_snapshot(tables, gaps, counts, groups, key_sets)


def _finalize_snapshot(tables, gaps, counts, groups, key_sets) -> dict:
    for name, spec in tables.items():
        spec["idx"] = sorted(spec["idx"], key=lambda i: (i["name"], tuple(i["cols"])))
        spec["cols"] = dict(sorted(spec["cols"].items()))
    return {
        "tables": dict(sorted(tables.items())),
        "parse_gaps": sorted(set(gaps)),
        "counts": counts or {},
        "groups": groups or {},
        "key_sets": key_sets or {},
    }


def _table_ident(dialect: str, database: str, table: str) -> str:
    return f"`{database}`.`{table}`" if dialect == "mysql" else f'public."{table}"'


def _live_counts(q, domain: str, dialect: str, database: str, side: str) -> dict[str, int]:
    """Row counts of the protocol-relevant system tables on either side."""
    if domain == "nacos":
        wanted = NACOS_COUNT_TABLES
    elif domain == "apollo" and side == "batata":
        # Upstream Apollo splits ConfigDB/PortalDB; only Batata's flat
        # apollo_* namespace has a single comparable count space.
        wanted = APOLLO_COUNT_TABLES
    else:
        return {}
    out: dict[str, int] = {}
    for table in wanted:
        try:
            rows = q(f"SELECT COUNT(*) FROM {_table_ident(dialect, database, table)}")
            if rows and rows[0] and rows[0][0].isdigit():
                out[table] = int(rows[0][0])
        except (RuntimeError, ValueError, IndexError):
            continue
    return out


def _nacos_config_groups(q, dialect: str, database: str) -> dict[str, int]:
    ident = _table_ident(dialect, database, "config_info")
    sql = (
        "SELECT "
        "SUM(CASE WHEN data_id LIKE 'nacos.ai.%' THEN 1 ELSE 0 END), "
        "SUM(CASE WHEN data_id LIKE 'agentspec__enc.%' THEN 1 ELSE 0 END), "
        "SUM(CASE WHEN group_id='nacos_internal' THEN 1 ELSE 0 END), COUNT(*) "
        f"FROM {ident}"
    )
    rows = q(sql)
    if not rows or len(rows[0]) < 4:
        return {}
    vals = [int(v) if v and v.isdigit() else 0 for v in rows[0][:4]]
    return {
        "nacos.ai.%": vals[0],
        "agentspec__enc.%": vals[1],
        "nacos_internal": vals[2],
        "total": vals[3],
    }


def _live_key_sets(q, domain: str, dialect: str, database: str,
                   side: str) -> dict[str, list[str]]:
    if domain == "nacos":
        probes = (("users", "username"), ("roles", "role"), ("tenant_info", "tenant_id"))
        mappings = [(f"{table}.{col}",
                     _table_ident(dialect, database, table), col) for table, col in probes]
    elif domain == "apollo" and side == "batata":
        mappings = [
            (f"{bt_table}.{bt_col}", _table_ident(dialect, database, bt_table), bt_col)
            for _, _, _, bt_table, bt_col in APOLLO_SEED_KEY_MAP
        ]
    elif domain == "apollo" and side == "upstream":
        mappings = [
            (f"{up_db}.{up_table}.{up_col}",
             f"`{up_db}`.`{up_table}`" if dialect == "mysql" else f'public."{up_table}"',
             up_col)
            for up_db, up_table, up_col, _, _ in APOLLO_SEED_KEY_MAP
        ]
    else:
        return {}
    out: dict[str, list[str]] = {}
    for key, ident, col in mappings:
        try:
            rows = q(f"SELECT {col} FROM {ident} ORDER BY {col}")
            out[key] = [r[0] for r in rows if r]
        except (RuntimeError, ValueError, IndexError):
            continue
    return out


_DB_NAME_RE = re.compile(r"^[A-Za-z0-9_]+$")


def _validate_db_name(database: str) -> None:
    if not _DB_NAME_RE.fullmatch(database):
        raise ValueError(f"invalid database identifier: {database!r}")


def _merge_snapshots(snaps: list[dict]) -> dict:
    """Merge upstream Apollo ConfigDB + PortalDB captures (shared table names)."""
    out: dict = {"tables": {}, "parse_gaps": [], "counts": {}, "groups": {}, "key_sets": {}}
    for snap in snaps:
        for table, spec in snap.get("tables", {}).items():
            out["tables"].setdefault(table, spec)  # ConfigDB's ServerConfig superset wins
        out["parse_gaps"] += snap.get("parse_gaps", [])
        for field in ("counts", "groups", "key_sets"):
            out[field].update(snap.get(field, {}))
    out["parse_gaps"] = sorted(set(out["parse_gaps"]))
    return out


def capture(domain: str, dialect: str, container: str, database: str,
            user: str, password: str, out: Path | None = None,
            label: str = "", side: str = "batata") -> dict:
    _require_scope(domain, dialect)
    databases = database.split("+")
    if len(databases) > 1 and domain != "apollo":
        raise ValueError("multi-database capture is only supported for apollo")
    for db in databases:
        _validate_db_name(db)
    snaps = [_capture_single(domain, dialect, container, db, user, password, side)
             for db in databases]
    snap = _merge_snapshots(snaps) if len(snaps) > 1 else snaps[0]
    snap.update({
        "captured_at": dt.datetime.now(dt.timezone.utc).isoformat(timespec="seconds"),
        "domain": domain,
        "dialect": dialect,
        "container": container,
        "database": database,
        "databases": databases,
        "label": label,
    })
    if out:
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(snap, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return snap


def _capture_single(domain: str, dialect: str, container: str, database: str,
                    user: str, password: str, side: str) -> dict:
    if dialect == "mysql":
        def q(sql):
            return _mysql_query(container, database, sql, user, password)
        snap = mysql_snapshot_from_rows(
            q("SELECT TABLE_NAME FROM information_schema.TABLES "
              f"WHERE TABLE_SCHEMA='{database}' AND TABLE_TYPE='BASE TABLE' ORDER BY TABLE_NAME"),
            q("SELECT TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, "
              "IF(COLUMN_DEFAULT IS NULL,'<NULL>',COLUMN_DEFAULT), EXTRA, COLUMN_KEY "
              f"FROM information_schema.COLUMNS WHERE TABLE_SCHEMA='{database}' "
              "ORDER BY TABLE_NAME, ORDINAL_POSITION"),
            q("SELECT TABLE_NAME, INDEX_NAME, NON_UNIQUE, SEQ_IN_INDEX, "
              "IFNULL(COLUMN_NAME,''), IF(SUB_PART IS NULL,'',SUB_PART) "
              f"FROM information_schema.STATISTICS WHERE TABLE_SCHEMA='{database}' "
              "AND INDEX_TYPE<>'FULLTEXT' ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX"),
            counts=_live_counts(q, domain, dialect, database, side),
            groups=_nacos_config_groups(q, dialect, database) if domain == "nacos" else None,
            key_sets=_live_key_sets(q, domain, dialect, database, side),
        )
    else:
        def q(sql):
            return _pg_query(container, database, sql, user, password)
        snap = postgres_snapshot_from_rows(
            q("SELECT table_name FROM information_schema.tables "
              "WHERE table_schema='public' AND table_type='BASE TABLE' ORDER BY table_name"),
            q("SELECT table_name, column_name, data_type, udt_name, "
              "COALESCE(character_maximum_length::text,'<NULL>'), "
              "COALESCE(datetime_precision::text,'<NULL>'), is_nullable, "
              "COALESCE(column_default,'<NULL>'), is_identity "
              "FROM information_schema.columns WHERE table_schema='public' "
              "ORDER BY table_name, ordinal_position"),
            q("SELECT tc.relname, ic.relname, i.indisunique, i.indisprimary, "
              "a.attname, k.ord FROM pg_index i "
              "JOIN pg_class tc ON tc.oid=i.indrelid "
              "JOIN pg_class ic ON ic.oid=i.indexrelid "
              "JOIN unnest(i.indkey::int2[]) WITH ORDINALITY AS k(attnum,ord) ON true "
              "LEFT JOIN pg_attribute a ON a.attrelid=tc.oid AND a.attnum=k.attnum "
              "WHERE tc.relnamespace='public'::regnamespace "
              "ORDER BY tc.relname, ic.relname, k.ord"),
            counts=_live_counts(q, domain, dialect, database, side),
            groups=_nacos_config_groups(q, dialect, database) if domain == "nacos" else None,
            key_sets=_live_key_sets(q, domain, dialect, database, side),
        )
    return snap


# ---------------------------------------------------------------------------
# comparison (advisory)
# ---------------------------------------------------------------------------
_GAP_TABLE_RE = re.compile(
    r"(?:(?:unknown )?table |(?:functional |prefix )?index )([A-Za-z_][A-Za-z0-9_]*)\."
)


def _scoped_gaps(gaps: list[str], scope_tables: set[str]) -> list[str]:
    """Keep introspection gaps belonging to the compared domain only.

    Unrecognized gap formats stay (fail-closed) rather than being dropped.
    """
    kept = []
    for gap in gaps:
        m = _GAP_TABLE_RE.search(gap)
        if m is None or m.group(1) in scope_tables:
            kept.append(gap)
    return sorted(set(kept))


def compare(domain: str, dialect: str, upstream: dict, batata: dict,
            up_label: str = "upstream", bt_label: str = "batata") -> dict:
    """Produce an advisory report dict; never raises on divergence."""
    _require_scope(domain, dialect)
    up_tables, bt_tables = upstream.get("tables", {}), batata.get("tables", {})
    result = {
        "domain": domain,
        "dialect": dialect,
        "upstream_label": up_label,
        "batata_label": bt_label,
        "table_counts": {"upstream": len(up_tables), "batata": len(bt_tables)},
        "schema_findings": [],
        "accepted_findings": [],
        "seed_findings": [],
        "takeover_findings": [],
        "parse_gaps": sorted(set(upstream.get("parse_gaps", [])) | set(batata.get("parse_gaps", []))),
        "consul_skipped": domain == "consul",
    }

    if domain == "nacos":
        # Batata deploys all plugins into one shared schema; scope structure
        # comparison to the Nacos migration domain (plus any upstream table)
        # so Apollo/Consul/migration tables do not produce false findings.
        dialect_key = "mysql" if dialect == "mysql" else "pg"
        domain_tables = set(nsd.parse_migrations()[0][dialect_key])
        scope_tables = domain_tables | set(up_tables)
        up_scoped = {k: v for k, v in up_tables.items() if k in scope_tables}
        bt_scoped = {k: v for k, v in bt_tables.items() if k in scope_tables}
        result["table_counts"] = {
            "upstream": len(up_tables), "batata": len(bt_tables),
            "upstream_domain": len(up_scoped), "batata_domain": len(bt_scoped),
        }
        result["other_domain_tables"] = sorted(set(bt_tables) - scope_tables)
        result["parse_gaps"] = _scoped_gaps(result["parse_gaps"], scope_tables)
        # nacos_schema_diff's dialect keys and ledger use "pg", not "postgresql".
        findings = nsd.compare_dialect(dialect_key, up_scoped, bt_scoped)
        for f in findings:
            status = nsd.LEDGER.status(f["key"])
            if status == "ACCEPTED":
                result["accepted_findings"].append(f)
            else:
                result["schema_findings"].append({**f, "classification": "UNLEDGERED_ADVISORY"})
        result["seed_findings"] = _compare_seed(dialect, upstream, batata)
        result["takeover_findings"] = _takeover_findings(dialect, upstream)
    elif domain == "apollo":
        # Protocol compatibility preserves apollo_* names; map upstream
        # ConfigDB/PortalDB PascalCase names onto snake_case apollo_* and compare
        # column/index structure under documented equivalence rules.
        up_norm = asd.normalize_upstream(up_tables)
        bt_norm = asd.normalize_batata(bt_tables)
        apollo = asd.classify(up_norm, bt_norm)
        scope_tables = set(up_tables) | set(bt_tables) | set(up_norm) | set(bt_norm)
        result["table_counts"] = {
            "upstream": len(up_tables), "batata": len(bt_tables),
            "upstream_domain": len(up_norm), "batata_domain": len(bt_norm),
            "upstream_databases": upstream.get("databases", []),
        }
        result["other_domain_tables"] = sorted(set(bt_tables) - set(bt_norm))
        result["parse_gaps"] = _scoped_gaps(result["parse_gaps"], scope_tables)
        result["schema_findings"] = apollo["schema_findings"]
        result["accepted_findings"] = apollo["accepted_findings"]
        result["rule_counts"] = apollo["rule_counts"]
        result["schema_scope"] = (
            "mapped apollo_* structure (upstream ConfigDB+PortalDB -> snake_case; "
            f"{len(asd.ACCEPTED_RULES)} documented equivalence rules; "
            "other divergences listed as UNLEDGERED_ADVISORY)"
        )
        result["seed_findings"] = _compare_apollo_seed(dialect, upstream, batata)
    return result


def _takeover_findings(dialect: str, upstream: dict) -> list[dict]:
    """Flag accepted divergences that only bite when adopting an upstream DB.

    Column types come from the upstream introspection snapshot (D6); D2's NULL
    row counts require row-level probing via ``scripts/nacos_takeover_check.py
    --probe`` and are reported as a standing checklist item.
    """
    ti = upstream.get("tables", {}).get("tenant_info", {}).get("cols", {})
    epoch_types = {
        f"tenant_info.{col}": ti[col].get("typ", "")
        for col in ntc.EPOCH_COLUMNS if col in ti
    }
    findings = [{
        "rule": "D2",
        "subject": "tenant_id / tenant_name",
        "detail": ("upstream allows NULL; Batata declares NOT NULL DEFAULT '' — "
                   "probe NULL rows with `python3 scripts/nacos_takeover_check.py "
                   "--probe` and normalize before takeover"),
        "sql": "",
        "classification": "TAKEOVER_CHECK_REQUIRED",
    }]
    for b in ntc.analyze(dialect, {}, epoch_types):
        findings.append({
            "rule": b["rule"],
            "subject": b["subject"],
            "detail": b["detail"],
            "sql": b["sql"],
            "classification": "TAKEOVER_CHECK_REQUIRED",
        })
    return findings


def _compare_seed(dialect: str, upstream: dict, batata: dict) -> list[dict]:
    out: list[dict] = []
    uc, bc = upstream.get("counts", {}), batata.get("counts", {})
    ug, bg = upstream.get("groups", {}), batata.get("groups", {})
    # Upstream 3.3.x Docker image bootstraps built-in config/AI assets from
    # skills-data.zip / agentspec-data.zip. All derived table/group skews (the
    # ~2271 config_info rows, his_config_info history, ai_resource*) share that
    # single root cause when Batata reports fewer rows.
    ai_bootstrap = sum(ug.get(k, 0) for k in NACOS_AI_SEED_PATTERNS + (NACOS_INTERNAL_GROUP,))
    derived = ("config_info", "his_config_info", "ai_resource",
               "ai_resource_version", "ai_resource_task")
    for table in sorted(set(uc) | set(bc)):
        u, b = uc.get(table, 0), bc.get(table, 0)
        if u != b:
            expected = b < u and (table in derived and ai_bootstrap > 0)
            out.append({
                "kind": "seed_row_count", "subject": table,
                "detail": f"upstream {u} vs batata {b} rows",
                "classification": "EXPECTED_AI_SEED_SKEW" if expected else "SEED_SKEW_NEEDS_REVIEW",
            })
    for key in sorted(set(ug) | set(bg)):
        u, b = ug.get(key, 0), bg.get(key, 0)
        if u != b:
            expected = (b < u and (
                key in NACOS_AI_SEED_PATTERNS + (NACOS_INTERNAL_GROUP,)
                or key == "total" and ai_bootstrap > 0
            ))
            out.append({
                "kind": "config_seed_group", "subject": key,
                "detail": f"upstream {u} vs batata {b} config_info rows",
                "classification": "EXPECTED_AI_SEED_SKEW" if expected else "SEED_SKEW_NEEDS_REVIEW",
            })
    uk, bk = upstream.get("key_sets", {}), batata.get("key_sets", {})
    for key in sorted(set(uk) | set(bk)):
        u, b = set(uk.get(key, [])), set(bk.get(key, []))
        if u != b:
            out.append({
                "kind": "seed_key_set", "subject": key,
                "detail": f"upstream-only {sorted(u - b)[:8]} "
                          f"({len(u - b)}); batata-only {sorted(b - u)[:8]} ({len(b - u)})",
                "classification": "SEED_SKEW_NEEDS_REVIEW",
            })
    return out


def _compare_apollo_seed(dialect: str, upstream: dict, batata: dict) -> list[dict]:
    """Compare upstream ApolloDB/PortalDB seed keys with Batata's apollo_* keys.

    Upstream splits ServerConfig across ApolloConfigDB and ApolloPortalDB while
    Batata keeps one apollo_server_config table, so both upstream ServerConfig
    key sets are unioned before comparison.
    """
    out: list[dict] = []
    uk, bk = upstream.get("key_sets", {}), batata.get("key_sets", {})
    pairs = list(APOLLO_SEED_KEY_MAP[2:])  # exact 1:1 mappings
    up_cfg = set(uk.get("ApolloConfigDB.ServerConfig.Key", []))
    up_portal = set(uk.get("ApolloPortalDB.ServerConfig.Key", []))
    if up_cfg or up_portal or bk.get("apollo_server_config.key"):
        pairs.insert(0, ("ApolloConfigDB+ApolloPortalDB", "ServerConfig", "Key",
                         "apollo_server_config", "key"))
    for up_db, up_table, up_col, bt_table, bt_col in pairs:
        key = "apollo_server_config.key" if bt_table == "apollo_server_config" \
            else f"{up_db}.{up_table}.{up_col}"
        u = set(uk.get(key, [])) if bt_table != "apollo_server_config" else (up_cfg | up_portal)
        b = set(bk.get(f"{bt_table}.{bt_col}", []))
        if u != b:
            classification = "SEED_SKEW_NEEDS_REVIEW"
            if (up_table == "Authorities" and bt_table == "apollo_authorities"
                    and bt_col == "authority"):
                # Batata's portal RBAC seeds ROLE_USER/ROLE_ADMIN/
                # ROLE_SUPER_ADMIN in addition to upstream's ROLE_user
                # (CI-matched on MySQL). Only those exact extra authorities
                # are accepted; any missing upstream authority is a review item.
                b_lower = {x.lower() for x in b}
                extra = b - u
                if ({x.lower() for x in u} <= b_lower and
                        extra <= {"ROLE_USER", "ROLE_ADMIN", "ROLE_SUPER_ADMIN"}):
                    classification = "EXPECTED_BATATA_RBAC_SEED_EXTENSION"
            out.append({
                "kind": "apollo_seed_key_set",
                "subject": f"{up_db}.{up_table}.{up_col} -> {bt_table}.{bt_col}",
                "detail": f"upstream-only {sorted(u - b)[:8]} ({len(u - b)}); "
                          f"batata-only {sorted(b - u)[:8]} ({len(b - u)})",
                "classification": classification,
            })
    return out


def render_report(report: dict) -> str:
    lines = [
        "# Live database advisory report",
        "",
        f"- Domain / dialect: `{report['domain']}` / `{report['dialect']}`",
        f"- Upstream: `{report['upstream_label']}` — **{report['table_counts']['upstream']} tables**",
        f"- Batata: `{report['batata_label']}` — **{report['table_counts']['batata']} tables**",
        f"- Generated: `{dt.datetime.now(dt.timezone.utc).isoformat(timespec='seconds')}`",
        "",
        "This is an **advisory** report; it never blocks `regression.sh`. "
        + ("Nacos structure findings share `scripts/nacos_schema_diff.py`'s ledger."
           if report["domain"] == "nacos" else
           "Apollo `apollo_*` tables are mapped to upstream ConfigDB/PortalDB names and "
           "structurally compared via `scripts/apollo_schema_diff.py`."),
        "",
    ]
    if "upstream_domain" in report["table_counts"]:
        tc = report["table_counts"]
        lines += [
            f"- Domain-scoped tables: upstream **{tc['upstream_domain']}**, "
            f"batata **{tc['batata_domain']}**; "
            f"other-plugin/migration tables in Batata's shared schema: "
            f"**{len(report.get('other_domain_tables', []))}** (excluded from structure diff)",
            "",
        ]
    if report.get("schema_scope"):
        lines += [f"Schema scope: {report['schema_scope']}", ""]
    lines += [
        "## Unledgered structure findings",
        "",
        "| kind | subject | detail |",
        "|---|---|---|",
    ]
    for f in report["schema_findings"]:
        lines.append(f"| `{f['kind']}` | `{f['subject']}` | {f['detail']} |")
    lines += ["", f"Accepted (ledger) divergences: **{len(report['accepted_findings'])}**", ""]
    if report.get("rule_counts"):
        lines += ["Accepted by rule:", ""]
        for rule, count in sorted(report["rule_counts"].items()):
            lines.append(f"- `{rule}`: {count} — {asd.ACCEPTED_RULES[rule]}")
        lines.append("")
    lines += [
        "## Seed / initialization data",
        "",
        "| kind | subject | detail | classification |",
        "|---|---|---|---|",
    ]
    for f in report["seed_findings"]:
        lines.append(
            f"| `{f['kind']}` | `{f['subject']}` | {f['detail']} | `{f['classification']}` |"
        )
    if report.get("takeover_findings"):
        lines += [
            "",
            "## Takeover checklist (adopting an upstream database)",
            "",
            "| rule | subject | detail | classification |",
            "|---|---|---|---|",
        ]
        for f in report["takeover_findings"]:
            lines.append(
                f"| `{f['rule']}` | `{f['subject']}` | {f['detail']} | "
                f"`{f['classification']}` |"
            )
        lines.append("")
        seen_sql: set[str] = set()
        for f in report["takeover_findings"]:
            if f.get("sql") and f["sql"] not in seen_sql:
                seen_sql.add(f["sql"])
                lines += [f"### `{f['rule']}` `{f['subject']}` proposed SQL", "",
                          "```sql", f["sql"], "```", ""]
        lines += ["Run `python3 scripts/nacos_takeover_check.py --probe "
                  "--dialect <mysql|postgresql> --container <c> --database <db>` "
                  "for a complete, read-only preflight report.", ""]
    lines += ["", "## Parser / introspection gaps", ""]
    for gap in report["parse_gaps"]:
        lines.append(f"- `{gap}`")
    if not report["parse_gaps"]:
        lines.append("- none")
    lines.append("")
    return "\n".join(lines)


def parse_pairs(text: str) -> list[dict]:
    """Parse domain:dialect:up_container:up_db:bt_container:bt_db lines."""
    pairs = []
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(":")
        if len(parts) != 6:
            raise ValueError(f"invalid live DB pair (expected 6 colon fields): {line!r}")
        domain, dialect, up_c, up_db, bt_c, bt_db = parts
        _require_scope(domain, dialect)
        pairs.append({
            "domain": domain, "dialect": dialect,
            "up_container": up_c, "up_database": up_db,
            "bt_container": bt_c, "bt_database": bt_db,
        })
    return pairs


def advisory(pairs: list[dict], user: str, password: str,
             report_dir: Path | None = None) -> int:
    if not pairs:
        print("LIVE DB ADVISORY: SKIP (no live DB pairs configured; "
              "set LIVE_DB_PAIRS or create data/live-db/pairs.txt)")
        return 0
    stamp = dt.datetime.now().strftime("%Y%m%d-%H%M%S")
    out_dir = report_dir or (REPORT_ROOT / stamp)
    out_dir.mkdir(parents=True, exist_ok=True)
    for pair in pairs:
        up_label = f"{pair['up_container']}/{pair['up_database']}"
        bt_label = f"{pair['bt_container']}/{pair['bt_database']}"
        try:
            up = capture(pair["domain"], pair["dialect"], pair["up_container"],
                         pair["up_database"], user, password,
                         out_dir / f"upstream-{pair['domain']}-{pair['dialect']}.json",
                         up_label, side="upstream")
            bt = capture(pair["domain"], pair["dialect"], pair["bt_container"],
                         pair["bt_database"], user, password,
                         out_dir / f"batata-{pair['domain']}-{pair['dialect']}.json",
                         bt_label, side="batata")
            rep = compare(pair["domain"], pair["dialect"], up, bt, up_label, bt_label)
            md = render_report(rep)
            report_path = out_dir / f"report-{pair['domain']}-{pair['dialect']}.md"
            report_path.write_text(md, encoding="utf-8")
            print(f"LIVE DB ADVISORY: {pair['domain']}/{pair['dialect']} "
                  f"tables {rep['table_counts']['upstream']} vs {rep['table_counts']['batata']}; "
                  f"unledgered={len(rep['schema_findings'])}, "
                  f"seed={len(rep['seed_findings'])}, gaps={len(rep['parse_gaps'])}; "
                  f"report={report_path}")
        except (RuntimeError, ValueError) as exc:
            # Advisory: capture/report failures are reported, never fatal.
            print(f"LIVE DB ADVISORY: SKIP {pair['domain']}/{pair['dialect']} ({exc})")
    return 0


# ---------------------------------------------------------------------------
# self-test (hermetic fixtures + mutants)
# ---------------------------------------------------------------------------
FIX_MYSQL_TABLES = [["config_info"], ["users"]]
FIX_MYSQL_COLS = [
    ["config_info", "id", "bigint(20) unsigned", "NO", "<NULL>", "auto_increment", "PRI"],
    ["config_info", "data_id", "varchar(255)", "NO", "<NULL>", "", ""],
    ["config_info", "group_id", "varchar(128)", "NO", "<NULL>", "", ""],
    ["config_info", "content", "longtext", "YES", "<NULL>", "", ""],
    ["config_info", "gmt_create", "datetime(3)", "NO", "CURRENT_TIMESTAMP(3)", "", ""],
    ["users", "username", "varchar(50)", "NO", "<NULL>", "", "PRI"],
]
FIX_MYSQL_IDX = [
    ["config_info", "PRIMARY", "0", "1", "id", ""],
    ["config_info", "idx_data_id", "1", "1", "data_id", ""],
    ["config_info", "idx_gmt_modified", "1", "1", "gmt_modified", ""],
    ["users", "PRIMARY", "0", "1", "username", ""],
]


def _record(results: list[tuple[str, bool]], name: str, ok: bool, detail: str = "") -> None:
    results.append((name, bool(ok)))
    print(f"[{'PASS' if ok else 'FAIL'}] {name}" + (f": {detail}" if detail and not ok else ""))


def self_test() -> int:
    results: list[tuple[str, bool]] = []
    _record(results, "nacos/mysql/pg + apollo/mysql + consul/none scope",
            DOMAIN_SCOPES == {"nacos": ("mysql", "postgresql"),
                              "apollo": ("mysql",), "consul": ()})
    for bad_domain, bad_dialect in (("consul", "mysql"), ("apollo", "postgresql"),
                                    ("nacos", "oracle"), ("unknown", "mysql")):
        try:
            _require_scope(bad_domain, bad_dialect)
            ok = False
        except ValueError:
            ok = True
        _record(results, f"reject out-of-scope {bad_domain}/{bad_dialect}", ok)

    snap = mysql_snapshot_from_rows(FIX_MYSQL_TABLES, FIX_MYSQL_COLS, FIX_MYSQL_IDX)
    _record(results, "MySQL snapshot table/column/index count",
            len(snap["tables"]) == 2 and len(snap["tables"]["config_info"]["cols"]) == 5
            and len(snap["tables"]["config_info"]["idx"]) == 3)
    _record(results, "MySQL snapshot normalizes canonical types",
            nsd.canon("mysql", snap["tables"]["config_info"]["cols"]["id"]) == "bigint(auto)"
            and nsd.canon("mysql", snap["tables"]["config_info"]["cols"]["content"]) == "text:rank3")
    # Mutant: a dropped column must be visible through compare_dialect().
    mutant = json.loads(json.dumps(snap))
    del mutant["tables"]["config_info"]["cols"]["content"]
    findings = nsd.compare_dialect("mysql", snap["tables"], mutant["tables"])
    _record(results, "mutant: dropped live column is detected",
            any(f["kind"] == "column_only_upstream"
                and f["subject"] == "config_info.content" for f in findings))
    # Mutant: an extra index must be visible too.
    mutant = json.loads(json.dumps(snap))
    mutant["tables"]["config_info"]["idx"].append(
        {"name": "idx_evil", "cols": ["data_id"], "unique": True, "pk": False})
    findings = nsd.compare_dialect("mysql", snap["tables"], mutant["tables"])
    _record(results, "mutant: extra live index is detected",
            any(f["kind"] == "index_extra" and "config_info:" in f["subject"] for f in findings))

    pg_tables = [["config_info"]]
    pg_cols = [
        ["config_info", "id", "bigint", "int8", "<NULL>", "<NULL>", "NO",
         "nextval('config_info_id_seq'::regclass)", "YES"],
        ["config_info", "data_id", "character varying", "varchar", "255", "<NULL>", "NO",
         "<NULL>", "NO"],
        ["config_info", "gmt_create", "timestamp without time zone", "timestamp", "<NULL>", "3",
         "NO", "now()", "NO"],
    ]
    pg_idx = [["config_info", "config_info_pkey", "t", "t", "id", "1"],
              ["config_info", "idx_data_id", "f", "f", "data_id", "2"]]
    pgsnap = postgres_snapshot_from_rows(pg_tables, pg_cols, pg_idx)
    _record(results, "PostgreSQL catalog maps varchar/timestamp/identity",
            nsd.canon("postgresql", pgsnap["tables"]["config_info"]["cols"]["data_id"])
            == "str(varchar,255)"
            and pgsnap["tables"]["config_info"]["cols"]["id"]["auto"] is True
            and nsd.canon("postgresql", pgsnap["tables"]["config_info"]["cols"]["gmt_create"])
            == "ts(timestamp,3)"
            and nsd.norm_default(pgsnap["tables"]["config_info"]["cols"]["gmt_create"]["default"])
            == "expr:current_timestamp")
    pg_cols_serial = [list(r) for r in pg_cols]
    pg_cols_serial[0][8] = "NO"  # bigserial relies on nextval(), not IDENTITY
    pgsnap_serial = postgres_snapshot_from_rows(pg_tables, pg_cols_serial, pg_idx)
    _record(results, "PostgreSQL bigserial nextval() implies auto",
            pgsnap_serial["tables"]["config_info"]["cols"]["id"]["auto"] is True)
    gap_snap = postgres_snapshot_from_rows(
        pg_tables, pg_cols,
        pg_idx + [["config_info", "idx_expr", "f", "f", "", "3"]])
    _record(results, "functional index fails closed as parse gap",
            any("idx_expr" in g for g in gap_snap["parse_gaps"]))
    prefix_snap = mysql_snapshot_from_rows(
        FIX_MYSQL_TABLES, FIX_MYSQL_COLS,
        FIX_MYSQL_IDX + [["config_info", "idx_prefix", "1", "1", "content", "10"]])
    _record(results, "prefix index fails closed as parse gap",
            any("idx_prefix" in g for g in prefix_snap["parse_gaps"]))

    up_seed = {
        "counts": {"config_info": 2271, "ai_resource": 42},
        "groups": {"nacos.ai.%": 900, "agentspec__enc.%": 1200,
                   "nacos_internal": 170, "total": 2271},
        "key_sets": {"users.username": ["nacos"]},
    }
    bt_seed = {
        "counts": {"config_info": 1, "ai_resource": 0},
        "groups": {"nacos.ai.%": 0, "agentspec__enc.%": 0,
                   "nacos_internal": 0, "total": 1},
        "key_sets": {"users.username": ["admin"]},
    }
    seed_findings = _compare_seed("mysql", up_seed, bt_seed)
    _record(results, "AI seed skew classified EXPECTED_AI_SEED_SKEW",
            sum(1 for f in seed_findings if f["classification"] == "EXPECTED_AI_SEED_SKEW") >= 5)
    _record(results, "non-AI seed key skew classified NEEDS_REVIEW",
            any(f["kind"] == "seed_key_set"
                and f["classification"] == "SEED_SKEW_NEEDS_REVIEW" for f in seed_findings))

    apollo_up = {"key_sets": {
        "ApolloConfigDB.ServerConfig.Key": ["namespace.lock.switch", "item.key.length.limit"],
        "ApolloPortalDB.Users.Username": ["apollo"],
    }}
    apollo_bt = {"key_sets": {
        "apollo_server_config.key": ["namespace.lock.switch"],
        "apollo_users.username": ["apollo"],
    }}
    apollo_up["tables"] = {"App": {
        "cols": {"AppId": {"typ": "varchar(64)", "unsigned": False, "not_null": True,
                           "default": "'default'", "pk": False, "auto": False}},
        "idx": []}}
    apollo_bt["tables"] = {"apollo_app": {
        "cols": {"app_id": {"typ": "varchar(64)", "unsigned": False, "not_null": True,
                            "default": "'default'", "pk": False, "auto": False}},
        "idx": []}}
    apollo_rep = compare("apollo", "mysql", apollo_up, apollo_bt)
    _record(results, "Apollo maps apollo_* structure and compares seed keys",
            apollo_rep["table_counts"]["upstream_domain"] == 1
            and apollo_rep["table_counts"]["batata_domain"] == 1
            and apollo_rep["schema_findings"] == []
            and len(apollo_rep["seed_findings"]) == 1
            and "item.key.length.limit" in apollo_rep["seed_findings"][0]["detail"])
    apollo_bad = json.loads(json.dumps(apollo_bt))
    apollo_bad["tables"]["apollo_app"]["cols"]["app_id"]["typ"] = "varchar(32)"
    apollo_bad_rep = compare("apollo", "mysql", apollo_up, apollo_bad)
    _record(results, "mutant: Apollo width narrowing is unledgered",
            any(f["kind"] == "type" and f["subject"] == "apollo_app.app_id"
                for f in apollo_bad_rep["schema_findings"]))
    auth_seed = {"ApolloPortalDB.Authorities.Authority": ["ROLE_user"]}
    auth_ok = _compare_apollo_seed("mysql", {"key_sets": auth_seed},
                                   {"key_sets": {"apollo_authorities.authority":
                                                 ["ROLE_USER", "ROLE_ADMIN",
                                                  "ROLE_SUPER_ADMIN"]}})
    _record(results, "Apollo additive admin authorities are an expected seed extension",
            len(auth_ok) == 1
            and auth_ok[0]["classification"] == "EXPECTED_BATATA_RBAC_SEED_EXTENSION")
    auth_bad = _compare_apollo_seed("mysql", {"key_sets": auth_seed},
                                    {"key_sets": {"apollo_authorities.authority":
                                                  ["ROLE_ADMIN"]}})
    _record(results, "mutant: missing upstream authority stays NEEDS_REVIEW",
            len(auth_bad) == 1
            and auth_bad[0]["classification"] == "SEED_SKEW_NEEDS_REVIEW")
    merged = _merge_snapshots([
        {"tables": {"App": {"cols": {}, "idx": []},
                    "ServerConfig": {"cols": {"Cluster": {}}, "idx": []}},
         "parse_gaps": ["prefix index App.IX_Name(Name(191))"],
         "key_sets": {"ApolloConfigDB.ServerConfig.Key": ["a"]}},
        {"tables": {"App": {"cols": {}, "idx": []},
                    "ServerConfig": {"cols": {}, "idx": []},
                    "Users": {"cols": {}, "idx": []}},
         "parse_gaps": ["prefix index App.IX_Name(Name(191))"],
         "key_sets": {"ApolloPortalDB.Users.Username": ["apollo"]}},
    ])
    _record(results, "multi-DB Apollo capture merges ConfigDB+PortalDB",
            set(merged["tables"]) == {"App", "ServerConfig", "Users"}
            and "Cluster" in merged["tables"]["ServerConfig"]["cols"]
            and len(merged["parse_gaps"]) == 1
            and len(merged["key_sets"]) == 2)
    try:
        capture("apollo", "mysql", "c", "ApolloConfigDB;DROP TABLE App", "u", "p")
        ok = False
    except ValueError:
        ok = True
    _record(results, "capture rejects invalid database identifiers", ok)

    _record(results, "upstream AI bootstrap skews config_info/total/history together",
            all(f["classification"] == "EXPECTED_AI_SEED_SKEW"
                for f in seed_findings
                if f["subject"] in ("config_info", "his_config_info", "total", "nacos.ai.%")))

    rep = compare("nacos", "mysql", snap, snap)
    _record(results, "advisory compare never raises on divergence",
            rep["table_counts"]["upstream"] == 2
            and render_report(rep).startswith("# Live database advisory report"))
    bt_mixed = json.loads(json.dumps(snap))
    bt_mixed["tables"]["apollo_app"] = {"cols": {}, "idx": []}
    bt_mixed["tables"]["seaql_migrations"] = {"cols": {}, "idx": []}
    rep_mixed = compare("nacos", "mysql", snap, bt_mixed)
    _record(results, "other-plugin tables excluded from Nacos structure diff",
            not any(f["kind"] == "table_only_batata" for f in rep_mixed["schema_findings"])
            and set(rep_mixed["other_domain_tables"]) == {"apollo_app", "seaql_migrations"})
    # Mutant: out-of-scope Apollo introspection gaps must not pollute Nacos report.
    bt_gaps = json.loads(json.dumps(bt_mixed))
    bt_gaps["parse_gaps"] = [
        "prefix index config_info.idx_prefix(content(10))",
        "prefix index apollo_namespace.uk_apollo_ns(cluster_name(128))",
        "unrecognized introspection gap",
    ]
    rep_gaps = compare("nacos", "mysql", snap, bt_gaps)
    _record(results, "out-of-scope introspection gaps excluded from Nacos report",
            "prefix index config_info.idx_prefix(content(10))" in rep_gaps["parse_gaps"]
            and "unrecognized introspection gap" in rep_gaps["parse_gaps"]
            and not any("apollo_namespace" in g for g in rep_gaps["parse_gaps"]))
    # Regression: nacos_schema_diff's ledger uses "pg", not "postgresql".
    pg_ledger_key = next(k for k in nsd.LEDGER.rows if k.startswith("pg:type:"))
    _, _, subject = pg_ledger_key.split(":", 2)
    pgt, pgc = subject.split(".")
    col_a = {"typ": "text", "unsigned": False, "not_null": False,
             "default": None, "pk": False, "auto": False}
    col_b = {"typ": "bigint", "unsigned": False, "not_null": False,
             "default": None, "pk": False, "auto": False}
    pg_rep = compare("nacos", "postgresql",
                     {"tables": {pgt: {"cols": {pgc: col_a}, "idx": []}}},
                     {"tables": {pgt: {"cols": {pgc: col_b}, "idx": []}}})
    _record(results, "postgresql dialect uses pg ledger keys",
            any(f["key"] == pg_ledger_key for f in pg_rep["accepted_findings"])
            and not any(f["key"] == pg_ledger_key for f in pg_rep["schema_findings"]))
    # Takeover checklist: D2 standing note + D6 type-based detection.
    pg_epoch_up = {"tables": {"tenant_info": {"cols": {
        "gmt_create": {"typ": "timestamp(6)"},
        "gmt_modified": {"typ": "timestamp(6)"},
    }, "idx": []}}}
    pg_takeover = compare("nacos", "postgresql", pg_epoch_up, {"tables": {}})
    _record(results, "PG upstream timestamp epoch columns flagged as takeover blockers",
            sum(1 for f in pg_takeover["takeover_findings"]
                if f["rule"] == "D6" and f["classification"] == "TAKEOVER_CHECK_REQUIRED") == 2
            and "extract(epoch from" in render_report(pg_takeover))
    mysql_epoch_up = {"tables": {"tenant_info": {"cols": {
        "gmt_create": {"typ": "bigint"},
        "gmt_modified": {"typ": "bigint"},
    }, "idx": []}}}
    mysql_takeover = compare("nacos", "mysql", mysql_epoch_up, {"tables": {}})
    _record(results, "MySQL bigint epoch columns produce D2 note only",
            len(mysql_takeover["takeover_findings"]) == 1
            and mysql_takeover["takeover_findings"][0]["rule"] == "D2"
            and "Takeover checklist" in render_report(mysql_takeover))
    mutant_epoch_up = json.loads(json.dumps(pg_epoch_up))
    mutant_epoch_up["tables"]["tenant_info"]["cols"]["gmt_create"]["typ"] = "bigint"
    _record(results, "mutant: fixing one PG epoch column drops one D6 finding",
            sum(1 for f in compare("nacos", "postgresql", mutant_epoch_up,
                                   {"tables": {}})["takeover_findings"]
                if f["rule"] == "D6") == 1)

    _record(results, "parse_pairs validates protocol scope",
            len(parse_pairs("# comment\nnacos:mysql:u:db:b:db2\n")) == 1)
    try:
        parse_pairs("consul:mysql:u:db:b:db2")
        ok = False
    except ValueError:
        ok = True
    _record(results, "parse_pairs rejects consul (in-memory)", ok)

    failed = [name for name, ok in results if not ok]
    total = len(results)
    if failed:
        print(f"SELF-TEST FAIL: {len(failed)}/{total} failed: {failed}")
        return 1
    print(f"SELF-TEST PASS: {total}/{total} live db advisory checks passed")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--capture", action="store_true")
    parser.add_argument("--compare", action="store_true")
    parser.add_argument("--advisory", action="store_true")
    parser.add_argument("--domain", choices=list(DOMAIN_SCOPES))
    parser.add_argument("--dialect", choices=("mysql", "postgresql"))
    parser.add_argument("--container", help="container running the database")
    parser.add_argument("--database", help="database/schema name")
    parser.add_argument("--user", default=os.environ.get("BATA_LIVE_DB_USER", "root"))
    parser.add_argument("--password", default=os.environ.get("BATA_LIVE_DB_PASSWORD", "devterry"))
    parser.add_argument("--out", type=Path)
    parser.add_argument("--upstream", type=Path)
    parser.add_argument("--batata", type=Path)
    parser.add_argument("--pairs", help="path to pairs.txt (advisory mode)")
    parser.add_argument("--report-dir", type=Path)
    parser.add_argument("--side", choices=("upstream", "batata"), default="batata",
                        help="seed probe namespace for --capture (default: batata)")
    args = parser.parse_args(argv[1:])

    if args.self_test:
        return self_test()
    if args.capture:
        if not all((args.domain, args.dialect, args.container, args.database)):
            parser.error("--capture requires --domain --dialect --container --database")
        snap = capture(args.domain, args.dialect, args.container, args.database,
                       args.user, args.password, args.out, side=args.side)
        print(f"CAPTURE OK: {args.domain}/{args.dialect} "
              f"{args.container}/{args.database}: {len(snap['tables'])} tables, "
              f"{len(snap['parse_gaps'])} parse gaps"
              + (f" -> {args.out}" if args.out else ""))
        return 0
    if args.compare:
        if not all((args.domain, args.dialect, args.upstream, args.batata)):
            parser.error("--compare requires --domain --dialect --upstream --batata")
        up = json.loads(args.upstream.read_text(encoding="utf-8"))
        bt = json.loads(args.batata.read_text(encoding="utf-8"))
        rep = compare(args.domain, args.dialect, up, bt,
                      up.get("label", str(args.upstream)), bt.get("label", str(args.batata)))
        md = render_report(rep)
        if args.out:
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(md, encoding="utf-8")
        print(md)
        return 0
    if args.advisory:
        pair_text = os.environ.get("LIVE_DB_PAIRS", "")
        if args.pairs:
            pair_text = args.pairs.read_text(encoding="utf-8")
        elif not pair_text and PAIRS_FILE.exists():
            pair_text = PAIRS_FILE.read_text(encoding="utf-8")
        return advisory(parse_pairs(pair_text), args.user, args.password, args.report_dir)
    parser.print_help()
    return 3


if __name__ == "__main__":
    sys.exit(main(sys.argv))
