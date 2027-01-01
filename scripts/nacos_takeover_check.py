#!/usr/bin/env python3
"""Read-only pre-flight check for adopting an upstream Nacos database in Batata.

Two accepted divergences in ``docs/compat/nacos/schema-baseline.md`` are harmless
on a fresh Batata database but can break **takeover of an existing upstream
database**:

* D2 — Batata declares ``tenant_id`` / ``tenant_name`` ``NOT NULL DEFAULT ''``
  while upstream allows ``NULL``.  Upstream rows with ``NULL`` tenant columns
  must be normalized to ``''`` before Batata runs, and unique-key collisions
  must be checked inside a transaction.
* D6 — Batata reads ``tenant_info.gmt_create`` / ``gmt_modified`` as epoch-millis
  ``bigint`` while upstream PostgreSQL DDL declares ``timestamp`` columns.  A
  timestamp column must be cast with ``extract(epoch ...) * 1000`` after
  verifying the stored values, never merely renamed.

This tool **never modifies a database**.  It reports blockers and prints the SQL
for an operator to review and run manually.  ``--self-test`` uses hermetic
fixtures and mutants; no podman or database is required.
"""
from __future__ import annotations

import argparse
import json
import re
import os
from pathlib import Path
import subprocess
import sys

D2_COLUMNS: dict[str, str] = {
    "config_info": "tenant_id",
    "config_info_gray": "tenant_id",
    "config_tags_relation": "tenant_id",
    "his_config_info": "tenant_id",
    "tenant_info": "tenant_id",
}
D2_TENANT_NAME_TABLE = "tenant_info"
D2_EXPECTED_COLUMNS = {
    ("config_info", "tenant_id"),
    ("config_info_gray", "tenant_id"),
    ("config_tags_relation", "tenant_id"),
    ("his_config_info", "tenant_id"),
    ("tenant_info", "tenant_id"),
    ("tenant_info", "tenant_name"),
}
EPOCH_COLUMNS = ("gmt_create", "gmt_modified")
TIMESTAMP_PREFIXES = ("timestamp", "datetime")
DIALECTS = ("mysql", "postgresql")


_IDENT_RE = re.compile(r"^[A-Za-z_][A-Za-z0-9_]*$")


def _ident(name: str) -> str:
    sql_name = str(name)
    if not _IDENT_RE.match(sql_name):
        raise ValueError(f"unsafe SQL identifier: {name!r}")
    return sql_name


def _dialect(dialect: str) -> str:
    if dialect not in DIALECTS:
        raise ValueError(f"unsupported dialect: {dialect!r}")
    return dialect


def _begin_sql(dialect: str) -> str:
    return "START TRANSACTION;" if dialect == "mysql" else "BEGIN;"


def _type_base(typ: str) -> str:
    parts = (typ or "").strip().lower().split("(")[0].split()
    return parts[0] if parts else ""


def _is_timestamp_type(typ: str) -> bool:
    return _type_base(typ) in TIMESTAMP_PREFIXES


def _is_bigint_type(typ: str) -> bool:
    return _type_base(typ) in ("bigint", "int8")


def null_counts_sql(dialect: str, database: str) -> list[tuple[str, str, str]]:
    """Return ``(table, column, query)`` for every D2 nullable tenant column."""
    db = _ident(database)
    queries: list[tuple[str, str, str]] = []
    for table, column in sorted(D2_COLUMNS.items()):
        queries.append((table, column,
                        f"SELECT COUNT(*) FROM `{db}`.`{_ident(table)}` "
                        f"WHERE `{_ident(column)}` IS NULL"
                        if dialect == "mysql" else
                        f"SELECT COUNT(*) FROM \"{db}\".\"{_ident(table)}\" "
                        f"WHERE \"{_ident(column)}\" IS NULL"))
    queries.append((D2_TENANT_NAME_TABLE, "tenant_name",
                    f"SELECT COUNT(*) FROM `{db}`.`{_ident(D2_TENANT_NAME_TABLE)}` "
                    "WHERE `tenant_name` IS NULL"
                    if dialect == "mysql" else
                    f"SELECT COUNT(*) FROM \"{db}\".\"{_ident(D2_TENANT_NAME_TABLE)}\" "
                    "WHERE \"tenant_name\" IS NULL"))
    return queries


def epoch_columns_sql(dialect: str, database: str) -> str:
    db = _ident(database)
    cols = ", ".join(f"'{c}'" for c in EPOCH_COLUMNS)
    if dialect == "mysql":
        return ("SELECT COLUMN_NAME, DATA_TYPE FROM information_schema.COLUMNS "
                f"WHERE TABLE_SCHEMA='{db}' AND TABLE_NAME='tenant_info' "
                f"AND COLUMN_NAME IN ({cols}) ORDER BY COLUMN_NAME")
    return ("SELECT column_name, data_type FROM information_schema.columns "
            f"WHERE table_schema='{db}' AND table_name='tenant_info' "
            f"AND column_name IN ({cols}) ORDER BY column_name")


def analyze(dialect: str, null_counts: dict[str, int],
            epoch_types: dict[str, str] | None = None) -> list[dict]:
    """Pure blocker analysis over captured facts; no I/O.

    ``null_counts`` keys are ``"table.column"``; ``epoch_types`` maps
    ``tenant_info.gmt_*`` to their column type spelling.
    """
    _dialect(dialect)
    q = "`" if dialect == "mysql" else '"'
    blockers: list[dict] = []

    for table, column in sorted(D2_COLUMNS.items()):
        count = int(null_counts.get(f"{table}.{column}", 0))
        if count > 0:
            blockers.append({
                "rule": "D2",
                "subject": f"{table}.{column}",
                "detail": f"{count} row(s) contain NULL; Batata declares NOT NULL DEFAULT ''",
                "sql": (
                    f"{_begin_sql(dialect)}\n"
                    f"UPDATE {q}{_ident(table)}{q} SET {q}{_ident(column)}{q} = '' "
                    f"WHERE {q}{_ident(column)}{q} IS NULL;\n"
                    "-- Verify affected row count and unique indexes before COMMIT; "
                    "ROLLBACK on any duplicate-key error.\n"
                    "COMMIT;"
                ),
            })
    tn_count = int(null_counts.get(f"{D2_TENANT_NAME_TABLE}.tenant_name", 0))
    if tn_count > 0:
        blockers.append({
            "rule": "D2",
            "subject": f"{D2_TENANT_NAME_TABLE}.tenant_name",
            "detail": f"{tn_count} row(s) contain NULL; Batata declares NOT NULL DEFAULT ''",
            "sql": (
                f"{_begin_sql(dialect)}\n"
                f"UPDATE {q}{D2_TENANT_NAME_TABLE}{q} SET {q}tenant_name{q} = '' "
                f"WHERE {q}tenant_name{q} IS NULL;\n"
                "-- Verify affected row count before COMMIT; ROLLBACK on error.\n"
                "COMMIT;"
            ),
        })

    for col in EPOCH_COLUMNS:
        typ = (epoch_types or {}).get(f"tenant_info.{col}", "")
        if _is_timestamp_type(typ):
            blocker = {
                "rule": "D6",
                "subject": f"tenant_info.{col}",
                "detail": (f"column type is {typ}; Batata reads epoch millis as "
                           "bigint, a plain rename will not convert wall-clock values"),
                "sql": "",
            }
            if dialect == "postgresql":
                casts = ", ".join(
                    f'ALTER COLUMN "{c}" TYPE bigint USING (extract(epoch from "{c}") * 1000)::bigint'
                    for c in EPOCH_COLUMNS
                )
                blocker["sql"] = (
                    "BEGIN;\n"
                    "-- Confirm the column really holds wall-clock timestamps "
                    "(not already epoch millis) before running:\n"
                    f'ALTER TABLE "tenant_info" {casts};\n'
                    "COMMIT;"
                )
            else:
                blocker["sql"] = (
                    "START TRANSACTION;\n"
                    "-- MySQL upstream DDL declares bigint epoch millis; convert "
                    "timestamp values explicitly before adopting Batata:\n"
                    f'ALTER TABLE `tenant_info` MODIFY COLUMN `{col}` bigint NOT NULL;\n'
                    "COMMIT;"
                )
            blockers.append(blocker)
        elif typ and not _is_bigint_type(typ):
            blockers.append({
                "rule": "D6",
                "subject": f"tenant_info.{col}",
                "detail": f"unexpected column type {typ}; Batata requires bigint epoch millis",
                "sql": "",
            })
    return blockers


def render_report(dialect: str, blockers: list[dict],
                  null_counts: dict[str, int] | None = None) -> str:
    lines = [
        "# Nacos upstream database takeover preflight",
        "",
        f"- Dialect: `{dialect}`",
        f"- Status: **{'BLOCKED' if blockers else 'CLEAN'}** "
        f"({len(blockers)} blocker(s))",
        "- Read-only check; SQL below is for manual operator review, never auto-applied.",
        "",
        "## Blockers",
        "",
    ]
    if not blockers:
        lines.append("(none)")
    seen_sql: set[str] = set()
    for b in blockers:
        lines += [
            f"### `{b['rule']}` `{b['subject']}`",
            "",
            b["detail"],
            "",
        ]
        if b["sql"] and b["sql"] not in seen_sql:
            seen_sql.add(b["sql"])
            lines += ["```sql", b["sql"], "```", ""]
    if null_counts is not None:
        lines += ["## Captured NULL counts", "", "| column | NULL rows |", "|---|---:|"]
        for key, value in sorted(null_counts.items()):
            lines.append(f"| `{key}` | {value} |")
        lines.append("")
    else:
        lines += ["- Note: NULL row counts were not supplied (use `--probe`); "
                  "D2 status is unverified.", ""]
    return "\n".join(lines)


def _probe(dialect: str, container: str, database: str, user: str,
           password: str, podman: str) -> tuple[dict[str, int], dict[str, str]]:
    if dialect == "mysql":
        base = ["mysql", "-uroot" if user == "root" else f"-u{user}", "-N", "-B", "-e"]
        env = {"MYSQL_PWD": password}
    else:
        base = ["psql", "-U", user, "-d", database, "-At", "-F", "\t", "-c"]
        env = {"PGPASSWORD": password}

    def q(sql: str) -> list[list[str]]:
        proc = subprocess.run([podman, "exec", *[x for kv in env.items()
                                                 for x in ("-e", f"{kv[0]}={kv[1]}")],
                               container, *base, sql],
                              capture_output=True, text=True)
        if proc.returncode != 0:
            raise RuntimeError(f"probe query failed: {sql}: {proc.stderr.strip()[:400]}")
        return [line.split("\t") for line in proc.stdout.splitlines() if line.strip()]

    null_counts: dict[str, int] = {}
    for table, column, sql in null_counts_sql(dialect, database):
        rows = q(sql)
        if not rows or not rows[0]:
            raise RuntimeError(f"probe returned no count for {table}.{column}")
        null_counts[f"{table}.{column}"] = int(rows[0][0])

    epoch_types: dict[str, str] = {}
    for row in q(epoch_columns_sql(dialect, database)):
        if len(row) >= 2:
            epoch_types[f"tenant_info.{row[0]}"] = row[1]
    return null_counts, epoch_types


def _load_snapshot(path: Path) -> tuple[str, dict[str, int], dict[str, str]]:
    data = json.loads(path.read_text(encoding="utf-8"))
    dialect = _dialect(data["dialect"])
    null_counts = {str(k): int(v) for k, v in data.get("null_counts", {}).items()}
    epoch_types: dict[str, str] = data.get("epoch_types", {})
    tables = data.get("tables", {})
    if isinstance(tables, dict) and "tenant_info" in tables:
        cols = tables["tenant_info"].get("cols", {})
        for col in EPOCH_COLUMNS:
            if col in cols and isinstance(cols[col], dict):
                epoch_types.setdefault(f"tenant_info.{col}", cols[col].get("typ", ""))
    return dialect, null_counts, epoch_types


def self_test() -> int:
    checks = 0

    def ok(cond: bool, label: str) -> None:
        nonlocal checks
        if not cond:
            raise AssertionError(f"self-test failed: {label}")
        checks += 1

    # Coverage invariant: all upstream D2 tenant columns are represented.
    actual_cols = {(t, c) for t, c in D2_COLUMNS.items()}
    actual_cols.add((D2_TENANT_NAME_TABLE, "tenant_name"))
    ok(actual_cols == D2_EXPECTED_COLUMNS, "D2 column coverage")

    # Clean takeover: no blockers.
    ok(analyze("mysql", {}, {"tenant_info.gmt_create": "bigint",
                             "tenant_info.gmt_modified": "bigint"}) == [],
       "clean mysql has no blockers")
    ok(analyze("postgresql", {}, {"tenant_info.gmt_create": "bigint",
                                  "tenant_info.gmt_modified": "bigint"}) == [],
       "clean pg has no blockers")

    # D2 detection + SQL shape.
    mysql_d2 = analyze("mysql", {"config_info.tenant_id": 7},
                       {"tenant_info.gmt_create": "bigint",
                        "tenant_info.gmt_modified": "bigint"})
    ok(len(mysql_d2) == 1 and mysql_d2[0]["rule"] == "D2", "single D2 blocker")
    ok("START TRANSACTION;" in mysql_d2[0]["sql"]
       and "SET `tenant_id` = ''" in mysql_d2[0]["sql"]
       and "ROLLBACK" in mysql_d2[0]["sql"], "mysql D2 transaction SQL")
    pg_d2 = analyze("postgresql", {"tenant_info.tenant_name": 3},
                    {"tenant_info.gmt_create": "bigint",
                     "tenant_info.gmt_modified": "bigint"})
    ok(len(pg_d2) == 1 and 'SET "tenant_name" = \'\'' in pg_d2[0]["sql"]
       and pg_d2[0]["sql"].startswith("BEGIN;"), "pg D2 transaction SQL")

    # All D2 tables are checked (mutant: dropping one table must fail).
    all_null = {f"{t}.{c}": 1 for t, c in D2_COLUMNS.items()}
    all_null["tenant_info.tenant_name"] = 1
    ok(len(analyze("postgresql", all_null, {})) == 6, "all D2 blockers detected")
    ok(len(null_counts_sql("postgresql", "nacos")) == 6, "all D2 probe queries")

    # D6 detection is independent of D2 and requires an explicit cast.
    pg_d6 = analyze("postgresql", {},
                    {"tenant_info.gmt_create": "timestamp(6)",
                     "tenant_info.gmt_modified": "timestamp(6)"})
    ok(len(pg_d6) == 2 and all(b["rule"] == "D6" for b in pg_d6),
       "pg D6 blockers independent of D2")
    ok("extract(epoch from" in pg_d6[0]["sql"] and "TYPE bigint" in pg_d6[0]["sql"],
       "pg D6 cast SQL")
    ok(not any("RENAME COLUMN" in b["sql"] for b in pg_d6), "no plain rename")
    ok(analyze("postgresql", {}, {"tenant_info.gmt_create": "int8",
                                  "tenant_info.gmt_modified": "int8"}) == [],
       "pg int8 recognized as bigint")
    ok(len(analyze("postgresql", {}, {"tenant_info.gmt_create": "jsonb"})) == 1,
       "unexpected epoch type flagged")

    # Type predicates (mutants).
    ok(_is_timestamp_type("timestamp(6) without time zone")
       and _is_timestamp_type("datetime")
       and not _is_timestamp_type("bigint")
       and not _is_timestamp_type("timestampish"), "type predicate")
    ok(_is_bigint_type("int8") and _is_bigint_type("bigint(20)")
       and not _is_bigint_type("timestamp(6)"), "bigint predicate")

    # Identifier validation fails closed.
    for bad in ("", "a; DROP TABLE x", "a.b", "1abc"):
        try:
            _ident(bad)
        except ValueError:
            checks += 1
        else:
            raise AssertionError(f"unsafe identifier accepted: {bad!r}")

    # Report rendering.
    report = render_report("postgresql", pg_d6, {"config_info.tenant_id": 0})
    ok("BLOCKED" in report and "D6" in report and "| `config_info.tenant_id` | 0 |" in report,
       "report rendering")
    ok("CLEAN" in render_report("mysql", []), "clean report rendering")
    ok(_begin_sql("mysql") == "START TRANSACTION;"
       and _begin_sql("postgresql") == "BEGIN;", "dialect transaction keyword")

    print(f"SELF-TEST PASS: nacos takeover preflight ({checks} cases)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--self-test", action="store_true")
    mode.add_argument("--probe", action="store_true",
                      help="read-only live DB probe via podman exec")
    mode.add_argument("--check-snapshot", type=Path,
                      help="analyze a captured JSON snapshot / probe result")
    parser.add_argument("--dialect", choices=DIALECTS)
    parser.add_argument("--container")
    parser.add_argument("--database", default="nacos")
    parser.add_argument("--user", default=os.environ.get("BATA_LIVE_DB_USER", "root"))
    parser.add_argument("--password", default=os.environ.get("BATA_LIVE_DB_PASSWORD", "devterry"))
    parser.add_argument("--podman", default="podman")
    parser.add_argument("--out", type=Path)
    parser.add_argument("--advisory", action="store_true",
                        help="always exit 0 even when blockers are found")
    args = parser.parse_args(argv)

    if args.self_test:
        return self_test()

    if args.probe:
        if not args.dialect or not args.container:
            parser.error("--probe requires --dialect and --container")
        null_counts, epoch_types = _probe(args.dialect, args.container, args.database,
                                          args.user, args.password, args.podman)
        dialect = args.dialect
    else:
        dialect, null_counts, epoch_types = _load_snapshot(args.check_snapshot)

    blockers = analyze(dialect, null_counts, epoch_types)
    report = render_report(dialect, blockers, null_counts or None)
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(report, encoding="utf-8")
    print(report)
    if blockers and not args.advisory:
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
