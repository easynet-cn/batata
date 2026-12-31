#!/usr/bin/env python3
"""Per-dialect schema gate: pinned upstream Nacos DDL vs Batata SeaORM migrations.

Batata ships no SQL DDL.  Its schema lives in SeaORM migrations
(`crates/batata-migration/src/m*.rs`) which SeaORM renders per backend, so a
"compare the SQL statements" check has nothing on our side to compare.  This
gate compares the *rendered shape* of both sides instead:

  upstream side   docs/compat/nacos/conf/{mysql,pg}-schema.sql, pinned by
                  UPSTREAM_PIN.txt and guarded by nacos_conf_drift.py.
  batata side     the migration DSL, read as source text (no Cargo build).

PER-DIALECT ONLY.  Upstream Nacos MySQL and PostgreSQL are not the same schema:
varchar widths, index names, DEFAULT clauses and tenant_info.gmt_* all differ
between them.  A MySQL-vs-PostgreSQL diff would be pure noise, so this tool
always compares one dialect against *its own* upstream and never cross-compares.

  --check       compare both dialects, print every divergence, and fail when a
                divergence is not on the ledger or a ledger row went stale
  --list        print the ledger and which of its rows are currently observed
  --self-test   hermetic fixtures + normalizer/comparator mutants + doc guards

Exit code 0 = ok, 1 = unaccepted divergence / stale ledger / broken parser
coverage, 3 = no mode selected.

Normalization -- the only equivalences this tool is allowed to assume
---------------------------------------------------------------------
  N1  integer display width is an artifact      `bigint(20)` == `bigint`
  N2  `unsigned` is stripped before the width   `bigint(20) unsigned` == `bigint`
  N3  PostgreSQL type aliases                   int8==bigint, int4==integer,
                                                int2==smallint, bool==boolean,
                                                bpchar==char
  N4  serial families are identity + auto       `bigserial` == `bigint` + auto
  N5  the MySQL text ladder is NOT folded       text/mediumtext/longtext keep
                                                ranks 1/2/3 and stay distinct
  N6  timestamp precision defaults differ       MySQL bare == (0), PostgreSQL
                                                bare == (6); an explicit
                                                precision is always compared
  N7  DEFAULT CURRENT_TIMESTAMP(n) folds to     the column *type* carries the
      `expr:current_timestamp`                  precision, so DEFAULT precision
                                                is documented in
                                                docs/compat/nacos/schema-baseline.md
                                                instead of being gated; a quoted
                                                'CURRENT_TIMESTAMP' literal stays
                                                distinct from the function
  N8  indexes are compared by SHAPE             (unique, ordered column tuple);
      names are their own finding               a rename surfaces as name-drift,
                                                never as a missing+extra pair;
                                                names are a multiset, so a
                                                duplicate on one side is caught
  N9  DEFAULT NULL == no DEFAULT                both spell a nullable column
                                                without a default value

Both sides fail closed on parse gaps: every migration `.col()`/index region is
reconciled against its source text, and every upstream DDL line/statement and
index column expression must be consumed or reported as a problem.

Ledger statuses
---------------
  ACCEPTED   a deliberate Batata design decision that will not change
  PLANNED    a known divergence with a fix scheduled in a later migration round.
             The vocabulary is kept, but no row uses it today: every recorded
             divergence is ACCEPTED, and the D3/D4/D5 rationales behind those
             rows are themselves verified against the pinned upstream DDL by
             upstream_conflict_problems().

Every ledger row is asserted in both directions: an unledgered divergence fails
the gate, and a ledger row that stops being observed also fails it, so the
ledger cannot rot into a list of stale excuses.
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CONF_DIR = ROOT / "docs" / "compat" / "nacos" / "conf"
MIG_DIR = ROOT / "crates" / "batata-migration" / "src"
BASELINE_DOC = ROOT / "docs" / "compat" / "nacos" / "schema-baseline.md"
PASS_MARKER = "SELF-TEST PASS: nacos schema diff normalization and ledger intact"
CHECK_MARKER = "NACOS SCHEMA DIFF OK"

ACCEPTED = "ACCEPTED"
PLANNED = "PLANNED"


# --------------------------------------------------------------------------
# identifier casing: mirror of heck::ToSnakeCase (what DeriveIden emits)
# --------------------------------------------------------------------------
def snake(name: str) -> str:
    """`GmtCreate` -> `gmt_create`; verified against heck 0.5 for every
    DeriveIden variant used in crates/batata-migration."""
    name = re.sub(r"([A-Z]+)([A-Z][a-z])", r"\1_\2", name)
    name = re.sub(r"([a-z0-9])([A-Z])", r"\1_\2", name)
    return name.lower()


# --------------------------------------------------------------------------
# upstream MySQL DDL
# --------------------------------------------------------------------------
_MYSQL_TABLE_RE = re.compile(
    r"CREATE TABLE\s+`([A-Za-z0-9_]+)`\s*\((.*?)\n\)\s*([^;]*);", re.S
)
_MYSQL_COL_RE = re.compile(
    r"`([A-Za-z0-9_]+)`\s+"
    r"([A-Za-z][A-Za-z0-9_]*(?:\s*\(\s*\d+(?:\s*,\s*\d+)?\s*\))?)"
    r"(\s+unsigned)?"
    r"(.*)$",
    re.I,
)
_MYSQL_INDEX_RE = re.compile(
    r"(UNIQUE\s+KEY|UNIQUE\s+INDEX|KEY|INDEX)\s+`([^`]+)`\s*\(([^)]*)\)", re.I
)
_MYSQL_PK_RE = re.compile(r"PRIMARY\s+KEY\s*\(([^)]*)\)", re.I)
_MYSQL_DEFAULT_RE = re.compile(r"\bDEFAULT\s+('(?:[^']|'')*'|\S+)", re.I)


_IDX_COL_PATTERNS = {
    "mysql": re.compile(r"^`([A-Za-z0-9_]+)`(?:\s+(?:ASC|DESC))?$", re.I),
    "pg": re.compile(r'^"?([A-Za-z0-9_]+)"?(?:\s+(?:ASC|DESC))?$', re.I),
}
_PK_COL_PATTERNS = {
    "mysql": re.compile(r"^`([A-Za-z0-9_]+)`$"),
    "pg": re.compile(r'^"?([A-Za-z0-9_]+)"?$'),
}
_PG_IGNORED_STMT_RE = re.compile(
    r"^(DROP\s+TABLE\s+IF\s+EXISTS|COMMENT\s+ON\s+(COLUMN|TABLE)|BEGIN|COMMIT)\b",
    re.I,
)


def _strip_sql_comments(text: str) -> str:
    no_block = re.sub(r"/\*.*?\*/", "", text, flags=re.S)
    return "\n".join(re.sub(r"--[^\n]*", "", line) for line in no_block.splitlines())


def _split_sql_statements(text: str) -> list[str]:
    """Split on `;` outside single-quoted literals (which may contain `;`)."""
    stmts: list[str] = []
    buf: list[str] = []
    in_quote = False
    for ch in text:
        if ch == "'":
            in_quote = not in_quote
            buf.append(ch)
        elif ch == ";" and not in_quote:
            stmt = "".join(buf).strip()
            if stmt:
                stmts.append(stmt)
            buf = []
        else:
            buf.append(ch)
    tail = "".join(buf).strip()
    if tail:
        stmts.append(tail)
    return stmts


def _columns_from_list(raw: str, dialect: str, kind: str, label: str,
                       problems: list[str]) -> list[str] | None:
    """Parse an index/PK column list, failing closed on expressions or prefixes.

    Silently taking `c.split()[0]` would drop a key prefix `(10)`, a
    functional index, or a `DESC` ordering -- all of which change the index
    shape the gate claims to compare.
    """
    pattern = _PK_COL_PATTERNS[dialect] if kind == "pk" else _IDX_COL_PATTERNS[dialect]
    cols: list[str] = []
    for chunk in raw.split(","):
        item = chunk.strip()
        found = pattern.match(item)
        if not found:
            problems.append(
                f"{dialect}: unparsed {kind} column expression in {label}: {item!r}"
            )
            return None
        cols.append(found.group(1))
    if not cols:
        problems.append(f"{dialect}: empty {kind} column list in {label}")
        return None
    return cols


def parse_mysql_with_coverage(text: str) -> tuple[dict, list[str]]:
    """Parse upstream MySQL DDL and report every construct it did not consume."""
    tables: dict[str, dict] = {}
    problems: list[str] = []
    clean = _strip_sql_comments(text)
    textual_names = re.findall(r"CREATE TABLE\s+`([A-Za-z0-9_]+)`", clean, re.I)
    if len(textual_names) != len(set(textual_names)):
        problems.append("mysql: duplicate CREATE TABLE statement")
    for match in _MYSQL_TABLE_RE.finditer(clean):
        name, body = match.group(1), match.group(2)
        cols: dict[str, dict] = {}
        indexes: list[dict] = []
        table_pk: list[str] = []
        for raw in body.split("\n"):
            line = raw.strip().rstrip(",")
            if not line:
                continue
            line = re.sub(r"\s+COMMENT\s+'(?:[^']|'')*'", "", line, flags=re.I)
            pk = _MYSQL_PK_RE.match(line)
            if pk:
                parsed = _columns_from_list(pk.group(1), "mysql", "pk", f"{name} primary key", problems)
                if parsed:
                    table_pk = parsed
                continue
            idx = _MYSQL_INDEX_RE.match(line)
            if idx:
                parsed = _columns_from_list(idx.group(3), "mysql", "index",
                                            f"{name}.{idx.group(2)}", problems)
                if parsed:
                    indexes.append(
                        {
                            "name": idx.group(2),
                            "cols": parsed,
                            "unique": bool(re.search(r"UNIQUE", idx.group(1), re.I)),
                            "pk": False,
                        }
                    )
                continue
            col = _MYSQL_COL_RE.match(line)
            if col:
                tail = col.group(4)
                default = None
                found = _MYSQL_DEFAULT_RE.search(tail)
                if found:
                    default = found.group(1)
                if re.search(r"\bDEFAULT\s+NULL\b", tail, re.I):
                    default = "NULL"
                cols[col.group(1)] = {
                    "typ": col.group(2).strip(),
                    "unsigned": bool(col.group(3)),
                    "not_null": bool(re.search(r"\bNOT\s+NULL\b", tail, re.I)),
                    "default": default,
                    "pk": bool(re.search(r"\bPRIMARY\s+KEY\b", tail, re.I)),
                    "auto": bool(re.search(r"\bAUTO_INCREMENT\b", tail, re.I)),
                }
                continue
            problems.append(f"mysql: unparsed line in table {name}: {line[:100]!r}")
        if table_pk:
            indexes.append({"name": "<primary>", "cols": table_pk, "unique": True, "pk": True})
        elif any(c["pk"] for c in cols.values()):
            # column-level `PRIMARY KEY` (the upstream `users` table) is the
            # same shape as a table-level PRIMARY KEY.
            indexes.append(
                {
                    "name": "<primary>",
                    "cols": [c for c, v in cols.items() if v["pk"]],
                    "unique": True,
                    "pk": True,
                }
            )
        tables[name] = {"cols": cols, "idx": indexes}
    if set(textual_names) != set(tables):
        problems.append(
            f"mysql: CREATE TABLE coverage mismatch: textual {sorted(textual_names)} "
            f"vs parsed {sorted(tables)}"
        )
    outside = _MYSQL_TABLE_RE.sub("", clean)
    for leftover in _split_sql_statements(outside):
        problems.append(f"mysql: unparsed statement outside CREATE TABLE: {leftover[:100]!r}")
    return tables, problems


def parse_mysql(text: str) -> dict:
    return parse_mysql_with_coverage(text)[0]


# --------------------------------------------------------------------------
# upstream PostgreSQL DDL
# --------------------------------------------------------------------------
_PG_TABLE_RE = re.compile(
    r'CREATE TABLE\s+"?([A-Za-z0-9_]+)"?\s*\((.*?)\n\)\s*(?:USING\s+\w+\s*)?;', re.S
)
_PG_COL_RE = re.compile(
    r'"?([A-Za-z0-9_]+)"?\s+'
    r'([A-Za-z][A-Za-z0-9_]*(?:\s*\(\s*\d+(?:\s*,\s*\d+)?\s*\))?)'
    r"(.*)$",
    re.I,
)
_PG_INDEX_RE = re.compile(
    r'CREATE\s+(UNIQUE\s+)?INDEX\s+"([^"]+)"\s+ON\s+"?([A-Za-z0-9_]+)"?'
    r"(?:\s+USING\s+\w+)?\s*\(([^)]*)\)",
    re.S,
)
_PG_PK_RE = re.compile(
    r'ALTER TABLE\s+"?([A-Za-z0-9_]+)"?\s+ADD CONSTRAINT\s+"([^"]+)"\s+'
    r"PRIMARY KEY\s*\(([^)]*)\)"
)
_PG_DEFAULT_RE = re.compile(r"\bDEFAULT\s+(::\w+|\S+)", re.I)


def parse_postgres_with_coverage(text: str) -> tuple[dict, list[str]]:
    """Parse upstream PostgreSQL DDL and report every construct it did not consume."""
    tables: dict[str, dict] = {}
    problems: list[str] = []
    clean = _strip_sql_comments(text)
    textual_names = re.findall(r'CREATE TABLE\s+"?([A-Za-z0-9_]+)"?', clean, re.I)
    if len(textual_names) != len(set(textual_names)):
        problems.append("pg: duplicate CREATE TABLE statement")
    for match in _PG_TABLE_RE.finditer(clean):
        name, body = match.group(1), match.group(2)
        cols: dict[str, dict] = {}
        table_pk: list[str] = []
        for raw in body.split("\n"):
            line = raw.strip().rstrip(",")
            if not line:
                continue
            if re.match(r"^(PRIMARY|UNIQUE|CONSTRAINT|FOREIGN|CHECK|EXCLUDE)\b", line, re.I):
                inline = re.match(r"PRIMARY\s+KEY\s*\(([^)]*)\)", line, re.I)
                if inline:
                    parsed = _columns_from_list(
                        inline.group(1), "pg", "pk", f"inline primary key in {name}", problems
                    )
                    if parsed:
                        table_pk = parsed
                else:
                    problems.append(f"pg: unparsed table constraint in {name}: {line[:100]!r}")
                continue
            col = _PG_COL_RE.match(line)
            if col:
                typ = col.group(2).strip()
                tail = col.group(3)
                default = None
                found = _PG_DEFAULT_RE.search(tail)
                if found:
                    default = found.group(1)
                cols[col.group(1)] = {
                    "typ": typ,
                    "unsigned": False,
                    "not_null": bool(re.search(r"\bNOT\s+NULL\b", tail, re.I)),
                    "default": default,
                    "pk": bool(re.search(r"\bPRIMARY\s+KEY\b", tail, re.I)),
                    "auto": "serial" in typ.lower(),
                }
                continue
            problems.append(f"pg: unparsed line in table {name}: {line[:100]!r}")
        tables[name] = {"cols": cols, "idx": [], "_inline_pk": table_pk}

    outside = _PG_TABLE_RE.sub("", clean)
    for piece in _split_sql_statements(outside):
        if _PG_IGNORED_STMT_RE.match(piece):
            continue
        idx = _PG_INDEX_RE.match(piece)
        if idx:
            table, idx_name = idx.group(3), idx.group(2)
            if table not in tables:
                problems.append(f"pg: index {idx_name} on unknown table {table}")
                continue
            parsed = _columns_from_list(
                idx.group(4), "pg", "index", f"{table}.{idx_name}", problems
            )
            if parsed:
                tables[table]["idx"].append(
                    {
                        "name": idx_name,
                        "cols": parsed,
                        "unique": bool(idx.group(1)),
                        "pk": False,
                    }
                )
            continue
        pk = _PG_PK_RE.match(piece)
        if pk:
            table, pk_name = pk.group(1), pk.group(2)
            if table not in tables:
                problems.append(f"pg: primary key {pk_name} on unknown table {table}")
                continue
            parsed = _columns_from_list(
                pk.group(3), "pg", "pk", f"{table}.{pk_name}", problems
            )
            if parsed:
                tables[table]["idx"].append(
                    {"name": pk_name, "cols": parsed, "unique": True, "pk": True}
                )
            continue
        problems.append(f"pg: unparsed statement outside CREATE TABLE: {piece[:120]!r}")

    textual_indexes = len(_PG_INDEX_RE.findall(clean))
    parsed_indexes = sum(1 for t in tables.values() for i in t["idx"] if not i.get("pk"))
    if textual_indexes != parsed_indexes:
        problems.append(
            f"pg: CREATE INDEX coverage mismatch: {textual_indexes} textual vs "
            f"{parsed_indexes} parsed"
        )
    textual_pks = len(_PG_PK_RE.findall(clean))
    parsed_pks = sum(1 for t in tables.values() for i in t["idx"]
                     if i.get("pk") and i["name"] != "<inline-pk>")
    if textual_pks != parsed_pks:
        problems.append(
            f"pg: ALTER TABLE PRIMARY KEY coverage mismatch: {textual_pks} textual "
            f"vs {parsed_pks} parsed"
        )
    if set(textual_names) != set(tables):
        problems.append(
            f"pg: CREATE TABLE coverage mismatch: textual {sorted(textual_names)} "
            f"vs parsed {sorted(tables)}"
        )
    for table in tables.values():
        inline = table.pop("_inline_pk")
        if inline:
            table["idx"].append(
                {"name": "<inline-pk>", "cols": inline, "unique": True, "pk": True}
            )
    return tables, problems


def parse_postgres(text: str) -> dict:
    return parse_postgres_with_coverage(text)[0]


# --------------------------------------------------------------------------
# batata SeaORM migrations
# --------------------------------------------------------------------------
# helper -> (mysql token, postgres token, not-null implied by the helper)
# `long_text` / `long_text_null` live in crates/batata-migration/src/column_helper.rs
# and branch on the backend; the implied NOT NULL is part of the helper.
COLUMN_HELPERS = {
    "big_integer": ("bigint", "bigint", False),
    "big_integer_null": ("bigint", "bigint", False),
    "integer": ("int", "integer", False),
    "string_len": ("varchar", "varchar", False),
    "string_len_null": ("varchar", "varchar", False),
    "char_len_null": ("char", "char", False),
    "text": ("text", "text", False),
    "text_null": ("text", "text", False),
    "boolean": ("bool", "boolean", False),
    "date_time": ("datetime", "timestamp", False),
    "long_text": ("longtext", "text", True),
    "long_text_null": ("longtext", "text", False),
}

_MIG_COL_RE = re.compile(
    r"\.col\(\s*([a-z_]+)\(\s*[A-Za-z0-9_]+::([A-Za-z0-9_]+)"
    r"(?:\s*,\s*(\d+))?"
    r"(?:\s*,\s*[A-Za-z0-9_.]+(?:\s*\(\s*\))?\s*,?)?"
    r"\s*\)",
    re.S,
)
_MIG_TABLE_RE = re.compile(r"\.table\(\s*([A-Za-z0-9_]+)::Table")
_MIG_INDEX_RE = re.compile(r"Index::create\(\)(.*?)\.to_owned\(\)", re.S)
_MIG_INDEX_NAME_RE = re.compile(r'\.\s*name\(\s*"([^"]+)"')
_MIG_INDEX_TABLE_RE = re.compile(r"\.\s*table\(\s*([A-Za-z0-9_]+)::Table")
_MIG_INDEX_COL_RE = re.compile(r"\.\s*col\(\s*[A-Za-z0-9_]+::([A-Za-z0-9_]+)\s*\)")


class MigrationParseError(ValueError):
    """Raised when a migration uses a construct this parser does not understand.

    A silent skip would let the gate pass on a parse gap, so anything unknown
    is a hard error rather than a warning.
    """


def _create_regions(text: str):
    """Yield (kind, body) for every `Table::create()` / `Index::create()` block.

    A create block ends at its own `.to_owned()`, so table regions never swallow
    the index blocks that follow them and vice versa.  Index regions contain
    `.col()` calls too (index columns), which is why coverage is counted per
    region kind instead of over the whole file.
    """
    for kind, marker in (("table", "Table::create()"), ("index", "Index::create()")):
        pos = 0
        while True:
            start = text.find(marker, pos)
            if start < 0:
                break
            end = text.find(".to_owned()", start)
            end = len(text) if end < 0 else end
            yield kind, text[start:end]
            pos = start + len(marker)


def _modifier_chain(text: str, pos: int) -> tuple[str, int]:
    """Consume a `.not_null().default(...)` chain with balanced parentheses.

    A naive `\\([^)]*\\)` stops at the inner `)` of nested calls such as
    `.default(Expr::current_timestamp()).not_null()`, silently dropping every
    modifier that follows.  Tracking paren depth keeps the whole chain, so
    modifier order cannot change what the parser sees.
    """
    parts: list[str] = []
    cur = pos
    while True:
        head = re.match(r"\s*\.\s*([a-z_][a-z0-9_]*)", text[cur:])
        if not head:
            break
        start = cur
        cur += head.end()
        tail = text[cur:]
        stripped = tail.lstrip()
        if stripped.startswith("("):
            open_at = cur + (len(tail) - len(stripped))
            depth = 0
            close_at = None
            for i in range(open_at, len(text)):
                if text[i] == "(":
                    depth += 1
                elif text[i] == ")":
                    depth -= 1
                    if depth == 0:
                        close_at = i + 1
                        break
            if close_at is None:
                break  # unterminated call: leave the rest unconsumed
            cur = close_at
        parts.append(text[start:cur])
    return "".join(parts), cur


def parse_migration_sources(sources) -> tuple[dict, list[str]]:
    """Parse migration sources into a per-dialect schema plus coverage problems.

    `sources` is an iterable of (file name, text).  Returns
    ({dialect: {table: {...}}}, [coverage problems]).
    """
    schema = {"mysql": {}, "pg": {}}
    problems: list[str] = []
    for file_name, text in sources:
        for kind, body in _create_regions(text):
            if kind == "index":
                name = _MIG_INDEX_NAME_RE.search(body)
                table = _MIG_INDEX_TABLE_RE.search(body)
                if not name or not table:
                    problems.append(
                        f"{file_name}: Index::create() without a name/table pair"
                    )
                    continue
                record = {
                    "name": name.group(1),
                    "cols": [snake(c) for c in _MIG_INDEX_COL_RE.findall(body)],
                    "unique": bool(re.search(r"\.\s*unique\(\)", body)),
                    "pk": False,
                }
                if not record["cols"]:
                    problems.append(f"{file_name}: index {record['name']} has no columns")
                    continue
                index_table = snake(table.group(1))
                for dialect in schema:
                    bucket = schema[dialect].setdefault(index_table, {"cols": {}, "idx": []})
                    bucket["idx"].append(dict(record))
                continue

            table = _MIG_TABLE_RE.search(body)
            if not table:
                problems.append(f"{file_name}: Table::create() without .table(X::Table)")
                continue
            table_name = snake(table.group(1))
            entries = []
            for match in _MIG_COL_RE.finditer(body):
                helper, variant, length = match.groups()
                mods, _end = _modifier_chain(body, match.end())
                if helper not in COLUMN_HELPERS:
                    raise MigrationParseError(
                        f"{file_name}: unknown column helper {helper!r}; "
                        "extend COLUMN_HELPERS (a silent skip would hide a divergence)"
                    )
                mysql_typ, pg_typ, implied_nn = COLUMN_HELPERS[helper]
                modifiers = mods or ""
                not_null = implied_nn or bool(re.search(r"\.\s*not_null\(\)", modifiers))
                auto = bool(re.search(r"\.\s*auto_increment\(\)", modifiers))
                primary = bool(re.search(r"\.\s*primary_key\(\)", modifiers))
                default = None
                if re.search(r"\.\s*default\(\s*Expr::current_timestamp", modifiers):
                    default = "CURRENT_TIMESTAMP"
                else:
                    quoted = re.search(r'\.\s*default\(\s*"([^"]*)"', modifiers)
                    numeric = re.search(r"\.\s*default\(\s*(-?\d+)\s*\)", modifiers)
                    if quoted:
                        default = quoted.group(1)
                    elif numeric:
                        default = numeric.group(1)
                entries.append(
                    {
                        "col": snake(variant),
                        "mysql": mysql_typ,
                        "pg": pg_typ,
                        "length": int(length) if length else None,
                        "not_null": not_null or primary or auto,
                        "default": default,
                        "pk": primary,
                        "auto": auto,
                    }
                )
            if not entries:
                problems.append(f"{file_name}: table {table_name} has no columns")
                continue
            primary_cols = [e["col"] for e in entries if e["pk"]]
            for entry in entries:
                for dialect in ("mysql", "pg"):
                    bucket = schema[dialect].setdefault(table_name, {"cols": {}, "idx": []})
                    bucket["cols"][entry["col"]] = {
                        "typ": entry["mysql"] if dialect == "mysql" else entry["pg"],
                        "length": entry["length"],
                        "not_null": entry["not_null"],
                        "default": entry["default"],
                        "pk": entry["pk"],
                        "auto": entry["auto"],
                        "unsigned": False,
                    }
            if primary_cols:
                for dialect in ("mysql", "pg"):
                    bucket = schema[dialect].setdefault(table_name, {"cols": {}, "idx": []})
                    bucket["idx"].append(
                        {"name": "<primary>", "cols": primary_cols, "unique": True, "pk": True}
                    )
    return schema, problems


def parse_migrations(directory: Path = MIG_DIR) -> tuple[dict, list[str]]:
    sources = [(path.name, path.read_text(encoding="utf-8"))
               for path in sorted(directory.glob("m*.rs"))]
    return parse_migration_sources(sources)


# --------------------------------------------------------------------------
# normalization
# --------------------------------------------------------------------------
TEXT_RANK = {"text": 1, "mediumtext": 2, "longtext": 3}
_INT_DISPLAY_WIDTH_RE = re.compile(
    r"^(bigint|bigserial|serial|smallserial|int|integer|smallint|tinyint|mediumint)"
    r"\s*\(\s*\d+\s*\)$"
)
_SERIAL_BASE = {"smallserial": "smallint", "serial": "integer", "bigserial": "bigint"}
_PG_ALIAS = {
    "int8": "bigint",
    "int4": "integer",
    "int2": "smallint",
    "bool": "boolean",
    "bpchar": "char",
}


def _str_form(kind: str, width) -> str:
    return f"str({kind},{width})"


def canon_mysql(typ: str, length=None) -> str:
    raw = typ.lower()
    if re.match(r"^(varchar|char)\s*\(", raw):
        found = re.match(r"^(varchar|char)\s*\(\s*(\d+)\s*\)$", raw)
        return _str_form(found.group(1), found.group(2))
    if raw in ("varchar", "char"):
        return _str_form(raw, length if length is not None else "AUTO")
    # N2: strip `unsigned` BEFORE the display width, or `bigint(20) unsigned`
    # survives as a distinct type.
    base = re.sub(r"\s+unsigned$", "", raw)
    if re.fullmatch(r"tinyint\s*\(\s*1\s*\)", base):
        return "bool"
    # N1: display width is an integer-type artifact only.  Never strip a
    # timestamp precision -- that is a real semantic difference.
    base = _INT_DISPLAY_WIDTH_RE.sub(lambda m: m.group(1), base)
    if base == "boolean":
        return "bool"
    if base in TEXT_RANK:
        return f"text:rank{TEXT_RANK[base]}"
    found = re.match(r"(datetime|timestamp)(?:\s*\(\s*(\d+)\s*\))?$", base)
    if found:
        # N6: MySQL's own default fractional-second precision is 0.
        return f"ts({found.group(1)},{found.group(2) or '0'})"
    return base


def canon_postgres(typ: str, length=None) -> str:
    raw = typ.lower()
    # N3/N4: alias, then fold the serial family onto its integer base.  Whether
    # the column is auto is a property of the column, appended by canon().
    base = _PG_ALIAS.get(_SERIAL_BASE.get(raw, raw), _SERIAL_BASE.get(raw, raw))
    if base == "boolean":
        return "bool"
    if re.match(r"^(varchar|char)\s*\(", base):
        found = re.match(r"^(varchar|char)\s*\(\s*(\d+)\s*\)$", base)
        return _str_form(found.group(1), found.group(2))
    if base in ("varchar", "char"):
        return _str_form(base, length if length is not None else "AUTO")
    if base == "text":
        return "text:rank1"
    found = re.match(r"^(timestamp|timestamptz)(?:\s*\(\s*(\d+)\s*\))?$", base)
    if found:
        # N6: PostgreSQL's own default fractional-second precision is 6.
        kind = "timestamp" if found.group(1) == "timestamptz" else found.group(1)
        return f"ts({kind},{found.group(2) or '6'})"
    return base


def canon(dialect: str, col: dict) -> str:
    """Canonical type of one column, including its auto-increment property.

    Auto-ness is part of the type here, not a separate finding: upstream writes
    `bigserial` / `bigint AUTO_INCREMENT` while Batata writes `bigint` plus
    `.auto_increment()` (SeaORM renders `GENERATED BY DEFAULT AS IDENTITY` on
    PostgreSQL), so the two spellings only meet once auto is folded in.
    """
    typ = (canon_mysql(col["typ"], col.get("length")) if dialect == "mysql"
           else canon_postgres(col["typ"], col.get("length")))
    return f"{typ}(auto)" if col.get("auto") else typ


def norm_default(value):
    """N7: unquoted CURRENT_TIMESTAMP(n) folds onto `expr:current_timestamp`;
    N9: DEFAULT NULL means the same thing as no DEFAULT.  Quoted literals are
    unwrapped and lowered like Rust-side `.default("...")` strings, but carry no
    `expr:` marker, so `'CURRENT_TIMESTAMP'` cannot masquerade as the function."""
    if value is None:
        return None
    text = str(value).strip()
    quoted = len(text) >= 2 and text.startswith("'") and text.endswith("'")
    low = (text[1:-1].replace("''", "'") if quoted else text).lower()
    if not quoted:
        if re.fullmatch(r"current_timestamp(\(\s*\d+\s*\))?", low):
            return "expr:current_timestamp"
        if low == "null":
            return None
    return low


def is_not_null(col: dict) -> bool:
    return bool(col.get("not_null") or col.get("pk") or col.get("auto"))


def index_shape(idx: dict) -> tuple:
    """N8: indexes are identified by shape; the name is reported separately."""
    return (bool(idx.get("unique")), tuple(idx.get("cols") or ()))


def shape_token(shape: tuple) -> str:
    return f"{'u' if shape[0] else '-'}({','.join(shape[1])})"


# --------------------------------------------------------------------------
# comparison
# --------------------------------------------------------------------------
KINDS = (
    "table_only_upstream",
    "table_only_batata",
    "column_only_upstream",
    "column_only_batata",
    "type",
    "nullability",
    "default",
    "index_missing",
    "index_extra",
    "index_name",
)


def _key(dialect: str, kind: str, subject: str) -> str:
    return f"{dialect}:{kind}:{subject}"


def compare_dialect(dialect: str, upstream: dict, batata: dict) -> list[dict]:
    findings: list[dict] = []

    def add(kind: str, subject: str, detail: str) -> None:
        findings.append({"key": _key(dialect, kind, subject), "kind": kind,
                         "subject": subject, "detail": detail})

    for table in sorted(set(upstream) - set(batata)):
        add("table_only_upstream", table, "table exists upstream only")
    for table in sorted(set(batata) - set(upstream)):
        add("table_only_batata", table, "table exists in Batata only")

    for table in sorted(set(upstream) & set(batata)):
        up_cols = upstream[table]["cols"]
        bt_cols = batata[table]["cols"]
        for col in sorted(set(up_cols) - set(bt_cols)):
            add("column_only_upstream", f"{table}.{col}",
                f"column missing in Batata (upstream {up_cols[col]['typ']})")
        for col in sorted(set(bt_cols) - set(up_cols)):
            add("column_only_batata", f"{table}.{col}",
                f"column added by Batata ({bt_cols[col]['typ']})")
        for col in sorted(set(up_cols) & set(bt_cols)):
            up, bt = up_cols[col], bt_cols[col]
            up_typ = canon(dialect, up)
            bt_typ = canon(dialect, bt)
            if up_typ != bt_typ:
                add("type", f"{table}.{col}", f"upstream {up_typ} vs Batata {bt_typ}")
            if is_not_null(up) != is_not_null(bt):
                add("nullability", f"{table}.{col}",
                    f"upstream {'NOT NULL' if is_not_null(up) else 'NULL'} vs "
                    f"Batata {'NOT NULL' if is_not_null(bt) else 'NULL'}")
            up_default = norm_default(up.get("default"))
            bt_default = norm_default(bt.get("default"))
            if up.get("auto") or bt.get("auto"):
                up_default = bt_default = None
            if up_default != bt_default:
                add("default", f"{table}.{col}",
                    f"upstream {up_default} vs Batata {bt_default}")

        up_by_shape: dict[tuple, list[str]] = {}
        bt_by_shape: dict[tuple, list[str]] = {}
        for idx in upstream[table]["idx"]:
            up_by_shape.setdefault(index_shape(idx), []).append(
                "<primary>" if idx.get("pk") else idx["name"]
            )
        for idx in batata[table]["idx"]:
            bt_by_shape.setdefault(index_shape(idx), []).append(
                "<primary>" if idx.get("pk") else idx["name"]
            )
        for shape in sorted(set(up_by_shape) - set(bt_by_shape), key=shape_token):
            add("index_missing", f"{table}:{shape_token(shape)}",
                f"index missing in Batata (upstream {up_by_shape[shape]})")
        for shape in sorted(set(bt_by_shape) - set(up_by_shape), key=shape_token):
            add("index_extra", f"{table}:{shape_token(shape)}",
                f"index added by Batata ({bt_by_shape[shape]})")
        for shape in sorted(set(up_by_shape) & set(bt_by_shape), key=shape_token):
            up_names, bt_names = up_by_shape[shape], bt_by_shape[shape]
            if sorted(up_names) != sorted(bt_names):
                add("index_name", f"{table}:{shape_token(shape)}",
                    f"upstream {up_names} vs Batata {bt_names}")
    return findings


# --------------------------------------------------------------------------
# divergence ledger
# --------------------------------------------------------------------------
class Ledger:
    def __init__(self, rows: dict[str, tuple[str, str]]) -> None:
        self.rows = rows

    def status(self, key: str):
        row = self.rows.get(key)
        return row[0] if row else None

    def unledgered(self, findings) -> list[dict]:
        return [f for f in findings if f["key"] not in self.rows]

    def stale(self, observed) -> list[str]:
        """Ledger rows that no longer match anything.

        A row that stops being observed means the divergence it excuses is gone,
        so keeping it would let the ledger rot into a list of stale excuses.
        """
        return sorted(set(self.rows) - set(observed))


# Each row records the decision, not just an excuse: ACCEPTED rows name the
# design principle that keeps them, PLANNED rows would name the migration round
# that will close them (no row uses PLANNED today -- see the baseline doc for
# why D1/D3/D4/D5 were accepted rather than scheduled).  Keys are produced by
# compare_dialect(), so a row that stops matching anything is reported as stale
# instead of quietly disappearing.
#
# Decision IDs D1-D10 are defined in docs/compat/nacos/schema-baseline.md.
# Keep the grouping below in sync with that document.
LEDGER = Ledger(
    {
        # ---- D1  gray timestamp precision (ACCEPTED) -------------------------
        "mysql:type:config_info_gray.gmt_create": (
            ACCEPTED, "D1: no code path orders gray gmt_create; see baseline D1"),
        "mysql:type:config_info_gray.gmt_modified": (
            ACCEPTED, "D1: no code path orders gray gmt_modified; see baseline D1"),
        "pg:type:config_info_gray.gmt_create": (
            ACCEPTED, "D1: closing it means a lossy timestamp(6)->(3) rewrite"),
        "pg:type:config_info_gray.gmt_modified": (
            ACCEPTED, "D1: closing it means a lossy timestamp(6)->(3) rewrite"),
        # ---- D2  tenant_id / tenant_name NOT NULL DEFAULT '' (ACCEPTED) ------
        "mysql:nullability:config_info.tenant_id": (
            ACCEPTED, "D2: Batata design decision, not a protocol requirement"),
        "mysql:nullability:config_info_gray.tenant_id": (
            ACCEPTED, "D2: Batata design decision, not a protocol requirement"),
        "mysql:nullability:config_tags_relation.tenant_id": (
            ACCEPTED, "D2: Batata design decision, not a protocol requirement"),
        "mysql:nullability:his_config_info.tenant_id": (
            ACCEPTED, "D2: Batata design decision, not a protocol requirement"),
        "mysql:nullability:tenant_info.tenant_id": (
            ACCEPTED, "D2: Batata design decision, not a protocol requirement"),
        "mysql:nullability:tenant_info.tenant_name": (
            ACCEPTED, "D2: Batata design decision, not a protocol requirement"),
        "pg:nullability:tenant_info.tenant_id": (
            ACCEPTED, "D2: Batata design decision, not a protocol requirement"),
        "pg:default:tenant_info.tenant_id": (
            ACCEPTED, "D2: ships the NOT NULL DEFAULT '' that goes with D2"),
        "pg:nullability:tenant_info.tenant_name": (
            ACCEPTED, "D2: Batata design decision, not a protocol requirement"),
        "pg:default:tenant_info.tenant_name": (
            ACCEPTED, "D2: ships the NOT NULL DEFAULT '' that goes with D2"),
        # ---- D3  index names (ACCEPTED) --------------------------------------
        "mysql:index_name:his_config_info:-(gmt_modified)": (
            ACCEPTED, "D3: upstream reuses idx_gmt_modified across tables; PG cannot"),
        "mysql:index_name:tenant_info:-(tenant_id)": (
            ACCEPTED, "D3: upstream reuses idx_tenant_id across tables; PG cannot"),
        "pg:index_name:config_info_gray:-(data_id,gmt_modified)": (
            ACCEPTED, "D3: upstream MySQL and PG name this shape differently"),
        "pg:index_name:config_info_gray:-(gmt_modified)": (
            ACCEPTED, "D3: upstream MySQL and PG name this shape differently"),
        "pg:index_name:his_config_info:-(gmt_modified)": (
            ACCEPTED, "D3: idx_gmt_modified is taken by config_info_gray on PG"),
        "pg:index_name:roles:u(username,role)": (
            ACCEPTED, "D3: upstream MySQL idx_user_role, upstream PG uk_username_role"),
        # ---- D4  config_info.group_id width (ACCEPTED) -----------------------
        "pg:type:config_info.group_id": (
            ACCEPTED, "D4: upstream PG 255 vs upstream MySQL 128; 128 kept"),
        # ---- D5  encrypted_data_key (ACCEPTED) -------------------------------
        "pg:type:config_info.encrypted_data_key": (
            ACCEPTED, "D5: upstream PG text vs upstream MySQL varchar(1024)"),
        "pg:default:config_info.encrypted_data_key": (
            ACCEPTED, "D5: Batata keeps NOT NULL DEFAULT '', upstream PG has none"),
        "pg:type:his_config_info.encrypted_data_key": (
            ACCEPTED, "D5: upstream PG text vs upstream MySQL varchar(1024)"),
        "pg:default:his_config_info.encrypted_data_key": (
            ACCEPTED, "D5: Batata keeps NOT NULL DEFAULT '', upstream PG has none"),
        # ---- D6  tenant_info.gmt_* epoch millis (ACCEPTED) -------------------
        "pg:type:tenant_info.gmt_create": (
            ACCEPTED, "D6: epoch millis is the authoritative upstream semantic"),
        "pg:default:tenant_info.gmt_create": (
            ACCEPTED, "D6: a bigint epoch column carries no timestamp DEFAULT"),
        "pg:type:tenant_info.gmt_modified": (
            ACCEPTED, "D6: epoch millis is the authoritative upstream semantic"),
        "pg:default:tenant_info.gmt_modified": (
            ACCEPTED, "D6: a bigint epoch column carries no timestamp DEFAULT"),
        # ---- D7  src_ip width on PostgreSQL (ACCEPTED) -----------------------
        "pg:type:config_info.src_ip": (
            ACCEPTED, "D7: upstream PG kept varchar(20); IPv6 needs 50"),
        "pg:type:his_config_info.src_ip": (
            ACCEPTED, "D7: upstream PG kept varchar(20); IPv6 needs 50"),
        # ---- D8  capacity DEFAULT clauses on PostgreSQL (ACCEPTED) -----------
        "pg:default:group_capacity.group_id": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:group_capacity.quota": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:group_capacity.usage": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:group_capacity.max_size": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:group_capacity.max_aggr_count": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:group_capacity.max_aggr_size": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:tenant_capacity.tenant_id": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:tenant_capacity.quota": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:tenant_capacity.usage": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:tenant_capacity.max_size": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:tenant_capacity.max_aggr_count": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        "pg:default:tenant_capacity.max_aggr_size": (
            ACCEPTED, "D8: upstream PG drops the DEFAULT that upstream MySQL keeps"),
        # ---- D9  Batata-only additions (ACCEPTED) ----------------------------
        "mysql:index_extra:config_info:-(tenant_id,group_id,gmt_modified)": (
            ACCEPTED, "D9: Batata query-path index, additive and safe"),
        "mysql:column_only_batata:users.source": (
            ACCEPTED, "D9: identity source (local/oauth/ldap), Batata-only column"),
        "pg:index_extra:config_info:-(tenant_id,group_id,gmt_modified)": (
            ACCEPTED, "D9: Batata query-path index, additive and safe"),
        "pg:index_extra:tenant_info:-(tenant_id)": (
            ACCEPTED, "D9: upstream PG lacks it, upstream MySQL has idx_tenant_id"),
        "pg:index_extra:tenant_info:u(id)": (
            ACCEPTED, "D9: upstream PG ships tenant_info without a PRIMARY KEY"),
        "pg:index_extra:users:u(username)": (
            ACCEPTED, "D9: upstream PG ships users without a PRIMARY KEY"),
        "pg:column_only_batata:users.source": (
            ACCEPTED, "D9: identity source (local/oauth/ldap), Batata-only column"),
        # ---- D10 AI task payload text ladder (ACCEPTED) ----------------------
        "mysql:type:ai_resource_task.task_payload": (
            ACCEPTED, "D10: Batata uses longtext for every payload; a strict superset"),
        "mysql:type:ai_resource_task.task_result": (
            ACCEPTED, "D10: Batata uses longtext for every payload; a strict superset"),
    }
)


# --------------------------------------------------------------------------
# parser coverage assertions
# --------------------------------------------------------------------------
def coverage_problems(schema: dict, source_texts) -> list[str]:
    """Assert the parser saw every construct the sources contain.

    A gate that silently skips an unparseable `.col()` or `Index::create()`
    would report a clean schema for a schema it never read, so every textual
    construct is counted and reconciled against what was parsed.
    """
    problems: list[str] = []
    textual_tables = 0
    textual_indexes = 0
    textual_cols = 0
    parsed_tables = 0
    parsed_indexes = 0
    parsed_cols = 0

    for _name, text in source_texts:
        for kind, body in _create_regions(text):
            if kind == "table":
                textual_tables += 1
                textual_cols += len(re.findall(r"\.col\(", body))
            else:
                textual_indexes += 1
    # Count the parsed side once: the same schema is materialised per dialect,
    # so summing across dialects would double every number.
    mysql = schema.get("mysql", {})
    for table in mysql.values():
        parsed_cols += len(table["cols"])
        parsed_indexes += sum(1 for idx in table["idx"] if not idx.get("pk"))
    parsed_tables = len(mysql)

    if textual_tables != parsed_tables:
        problems.append(
            f"coverage: {textual_tables} Table::create() blocks but {parsed_tables} parsed"
        )
    if textual_indexes != parsed_indexes:
        problems.append(
            f"coverage: {textual_indexes} Index::create() blocks but {parsed_indexes} parsed"
        )
    if textual_cols != parsed_cols:
        problems.append(
            f"coverage: {textual_cols} textual .col( calls (table blocks only) but "
            f"{parsed_cols} parsed columns"
        )
    lib = MIG_DIR / "lib.rs"
    if lib.is_file():
        found = re.search(r"MIGRATION_COUNT\s*:\s*usize\s*=\s*(\d+)", lib.read_text(encoding="utf-8"))
        files = len(list(MIG_DIR.glob("m*.rs")))
        if found and int(found.group(1)) != files:
            problems.append(
                f"coverage: lib.rs MIGRATION_COUNT={found.group(1)} but {files} migration files"
            )
    return problems


# --------------------------------------------------------------------------
# upstream self-consistency
# --------------------------------------------------------------------------
# Columns whose D3/D4/D5 rationale is "upstream does not agree with itself, so
# no single uniform Batata choice can match both dialects", with the decision
# that rests on them so a failure names the decision instead of a pair of them.
_CONFLICT_COLUMNS = (
    ("config_info", "group_id", "D4"),                 # 128 vs 255
    ("config_info", "encrypted_data_key", "D5"),       # varchar(1024) vs text
    ("his_config_info", "encrypted_data_key", "D5"),   # same
)
# Index shapes whose upstream name differs between the two dialects, and the
# names upstream MySQL reuses across tables (legal there, impossible on PG).
_CONFLICT_SHAPES = (
    ("config_info_gray", "-(data_id,gmt_modified)"),
    ("config_info_gray", "-(gmt_modified)"),
    ("roles", "u(username,role)"),
)
_REUSED_MYSQL_NAMES = ("idx_gmt_modified", "idx_tenant_id")


def upstream_conflict_problems(upstream: dict) -> list[str]:
    """Check the D3/D4/D5 rationales against the pinned upstream DDL.

    Those three decisions read "ACCEPTED because upstream Nacos' own MySQL and
    PostgreSQL DDL disagree with each other, so a uniform Batata schema cannot
    match both". That is a claim about the reference files, not an opinion, so
    it is verified here rather than left as prose: a re-sync that makes upstream
    agree with itself would make the rationales stale, and this fails to say so.
    """
    problems: list[str] = []
    my, pg = upstream.get("mysql", {}), upstream.get("pg", {})

    for table, col, decision in _CONFLICT_COLUMNS:
        up_my = my.get(table, {}).get("cols", {}).get(col)
        up_pg = pg.get(table, {}).get("cols", {}).get(col)
        if up_my is None or up_pg is None:
            problems.append(
                f"rationale: {table}.{col} is missing from one upstream DDL; "
                f"decision {decision} no longer describes the pinned files"
            )
            continue
        if canon("mysql", up_my) == canon("pg", up_pg):
            problems.append(
                f"rationale: upstream MySQL and PostgreSQL now agree on "
                f"{table}.{col} ({canon('mysql', up_my)}); "
                f"decision {decision} is stale"
            )

    # D3: upstream MySQL reuses one index name across tables, which is legal
    # because MySQL index names are table-scoped.  PostgreSQL index names are
    # schema-global, so upstream PostgreSQL had to rename them -- the two DDLs
    # therefore cannot share a name for the same shape.
    def names_by_table(schema: dict) -> dict[str, set]:
        out: dict[str, set] = {}
        for table, tbl in schema.items():
            for idx in tbl["idx"]:
                if idx.get("pk"):
                    continue
                out.setdefault(idx["name"], set()).add(table)
        return out

    reused = {name for name, tables in names_by_table(my).items() if len(tables) > 1}
    missing = sorted(set(_REUSED_MYSQL_NAMES) - reused)
    if missing:
        problems.append(
            f"rationale: upstream MySQL no longer reuses {missing} across tables; "
            "D3 no longer describes the pinned files"
        )
    pg_reused = sorted(name for name, tables in names_by_table(pg).items()
                       if len(tables) > 1)
    if pg_reused:
        problems.append(
            f"rationale: upstream PostgreSQL reuses index name(s) {pg_reused} "
            "across tables, which a schema-global namespace cannot express"
        )

    def shapes(schema: dict) -> dict:
        out: dict = {}
        for table, tbl in schema.items():
            for idx in tbl["idx"]:
                if idx.get("pk"):
                    continue
                out.setdefault((table, index_shape(idx)), set()).add(idx["name"])
        return out

    my_shapes, pg_shapes = shapes(my), shapes(pg)
    for table, token in _CONFLICT_SHAPES:
        shape = next((s for (t, s), _ in my_shapes.items()
                      if t == table and shape_token(s) == token), None)
        if shape is None or (table, shape) not in pg_shapes:
            problems.append(
                f"rationale: {table} {token} is not present in both upstream DDLs; "
                "D3 no longer describes the pinned files"
            )
        elif my_shapes[(table, shape)] == pg_shapes[(table, shape)]:
            problems.append(
                f"rationale: upstream now agrees on the name of "
                f"{table} {token}; D3 is stale"
            )
    return problems


# --------------------------------------------------------------------------
# modes
# --------------------------------------------------------------------------
def load_schemas():
    mysql_ddl = (CONF_DIR / "mysql-schema.sql").read_text(encoding="utf-8")
    pg_ddl = (CONF_DIR / "pg-schema.sql").read_text(encoding="utf-8")
    up_mysql, my_problems = parse_mysql_with_coverage(mysql_ddl)
    up_pg, pg_problems = parse_postgres_with_coverage(pg_ddl)
    up = {"mysql": up_mysql, "pg": up_pg}
    batata, parse_problems = parse_migrations()
    sources = [(path.name, path.read_text(encoding="utf-8"))
               for path in sorted(MIG_DIR.glob("m*.rs"))]
    problems = list(my_problems) + list(pg_problems) + parse_problems
    return up, batata, sources, problems


def check() -> int:
    try:
        upstream, batata, sources, problems = load_schemas()
    except (OSError, MigrationParseError) as error:
        print(f"nacos_schema_diff: {error}", file=sys.stderr)
        return 1
    problems = list(problems) + coverage_problems(batata, sources)
    if problems:
        for line in problems:
            print(f"[FAIL] {line}")
        print("parser coverage is incomplete; the comparison below would be meaningless")
        return 1
    # The ledger rows are only honest while the decisions behind them still
    # describe the pinned upstream DDL.  A re-sync that makes upstream MySQL and
    # PostgreSQL agree with each other would turn D1/D3/D4/D5 into stale
    # justification, so that is checked before anything else is printed.
    stale_rationale = upstream_conflict_problems(upstream)
    if stale_rationale:
        for line in stale_rationale:
            print(f"[FAIL] {line}")
        print("the accepted decisions no longer describe the pinned upstream DDL")
        return 1

    failed = 0
    observed: set[str] = set()
    for dialect in ("mysql", "pg"):
        findings = compare_dialect(dialect, upstream[dialect], batata[dialect])
        n_tables = len(set(upstream[dialect]) & set(batata[dialect]))
        n_cols = sum(
            len(set(upstream[dialect][t]["cols"]) | set(batata[dialect][t]["cols"]))
            for t in set(upstream[dialect]) & set(batata[dialect])
        )
        print(f"=== {dialect}: {n_tables} shared tables, {n_cols} columns compared ===")
        for finding in findings:
            observed.add(finding["key"])
            status = LEDGER.status(finding["key"])
            mark = status if status else "UNACCEPTED"
            print(f"  [{mark:>10}] {finding['kind']:<20} {finding['subject']}"
                  f"  -- {finding['detail']}")
        unledgered = LEDGER.unledgered(findings)
        if not unledgered:
            print(f"  all {len(findings)} divergence(s) are on the ledger")
        failed = 1 if unledgered else failed

    stale = LEDGER.stale(observed)
    if stale:
        failed = 1
        for key in stale:
            print(f"[FAIL] ledger row no longer observed (remove it): {key}")
    if failed:
        print("nacos schema diverges from upstream without an accepted decision")
        return 1
    print(f"{CHECK_MARKER}: every divergence is on the ledger "
          f"({len(LEDGER.rows)} rows, both dialects)")
    return 0


def list_ledger() -> int:
    try:
        upstream, batata, sources, problems = load_schemas()
    except (OSError, MigrationParseError) as error:
        print(f"nacos_schema_diff: {error}", file=sys.stderr)
        return 1
    observed: set[str] = set()
    for dialect in ("mysql", "pg"):
        for finding in compare_dialect(dialect, upstream[dialect], batata[dialect]):
            observed.add(finding["key"])
    for key in sorted(LEDGER.rows):
        status, reason = LEDGER.rows[key]
        mark = "observed" if key in observed else "STALE   "
        print(f"[{mark}] {status:<8} {key}\n           {reason}")
    for key in sorted(observed - set(LEDGER.rows)):
        print(f"[unledgered]          {key}")
    return 0


# --------------------------------------------------------------------------
# self test
# --------------------------------------------------------------------------
FIXTURE_MYSQL = """
CREATE TABLE `fixture_table` (
    `id` bigint(20) unsigned NOT NULL AUTO_INCREMENT COMMENT 'pk',
    `data_id` varchar(255) NOT NULL COMMENT 'id',
    `group_id` varchar(128) DEFAULT NULL COMMENT 'group',
    `content` longtext NOT NULL COMMENT 'body',
    `gmt_create` datetime NOT NULL DEFAULT CURRENT_TIMESTAMP COMMENT 'created',
    `tenant_id` varchar(128) NOT NULL DEFAULT '' COMMENT 'namespace',
    `flag` int NOT NULL DEFAULT 0 COMMENT 'flag',
    PRIMARY KEY (`id`),
    UNIQUE KEY `uk_fixture` (`data_id`,`tenant_id`),
    KEY `idx_gmt_create` (`gmt_create`)
) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;
"""

FIXTURE_PG = """
CREATE TABLE "fixture_table" (
  "id" bigserial NOT NULL,
  "data_id" varchar(255) NOT NULL,
  "group_id" varchar(128),
  "content" text NOT NULL,
  "gmt_create" timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP,
  "tenant_id" varchar(128) NOT NULL DEFAULT '',
  "flag" int4 NOT NULL DEFAULT 0
)
;
CREATE UNIQUE INDEX "uk_fixture" ON "fixture_table" USING btree (
  "data_id" ASC,
  "tenant_id" ASC
);
CREATE INDEX "idx_gmt_create" ON "fixture_table" USING btree ("gmt_create" ASC);
ALTER TABLE "fixture_table" ADD CONSTRAINT "fixture_table_pkey" PRIMARY KEY ("id");
"""

FIXTURE_MIGRATION = """
use sea_orm_migration::{prelude::*, schema::*};

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(FixtureTable::Table)
                    .if_not_exists()
                    .col(big_integer(FixtureTable::Id).auto_increment().primary_key())
                    .col(string_len(FixtureTable::DataId, 255).not_null())
                    .col(string_len_null(FixtureTable::GroupId, 128))
                    .col(long_text(FixtureTable::Content, manager.get_database_backend()).not_null())
                    .col(
                        date_time(FixtureTable::GmtCreate)
                            .not_null()
                            .default(Expr::current_timestamp()),
                    )
                    .col(string_len(FixtureTable::TenantId, 128).not_null().default(""))
                    .col(integer(FixtureTable::Flag).not_null().default(0))
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("uk_fixture")
                    .table(FixtureTable::Table)
                    .col(FixtureTable::DataId)
                    .col(FixtureTable::TenantId)
                    .unique()
                    .if_not_exists()
                    .to_owned(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_gmt_create")
                    .table(FixtureTable::Table)
                    .col(FixtureTable::GmtCreate)
                    .if_not_exists()
                    .to_owned(),
            )
            .await?;
        Ok(())
    }
}
"""

# (dialect, upstream type, upstream auto, batata type, batata auto, length, equal?)
NORMALIZER_CASES = [
    ("mysql", "bigint(20)", False, "bigint", False, None, True),        # N1
    ("mysql", "bigint(20) unsigned", False, "bigint", False, None, True),  # N2
    ("mysql", "int(11)", False, "int", False, None, True),              # N1
    ("mysql", "tinyint(1)", False, "bool", False, None, True),
    ("mysql", "text", False, "text", False, None, True),
    ("mysql", "text", False, "longtext", False, None, False),           # N5 never folds
    ("mysql", "datetime", False, "datetime", False, None, True),
    ("mysql", "datetime(3)", False, "datetime", False, None, False),    # N6 explicit
    ("mysql", "varchar(128)", False, "varchar", False, 128, True),
    ("mysql", "varchar(128)", False, "varchar", False, 255, False),
    ("mysql", "bigint(20)", True, "bigint", True, None, True),          # N1 + auto
    ("pg", "int4", False, "integer", False, None, True),                # N3
    ("pg", "int8", False, "bigint", False, None, True),                 # N3
    ("pg", "bool", False, "boolean", False, None, True),                # N3
    ("pg", "bigserial", True, "bigint", True, None, True),              # N4
    ("pg", "serial", True, "integer", True, None, True),                # N4
    ("pg", "bigserial", True, "bigint", False, None, False),            # auto is real
    ("pg", "text", False, "text", False, None, True),
    ("pg", "timestamp", False, "timestamp", False, None, True),         # N6 default 6
    ("pg", "timestamp(3)", False, "timestamp", False, None, False),     # N6 explicit
    ("pg", "varchar(255)", False, "varchar", False, 255, True),
    ("pg", "varchar(128)", False, "varchar", False, 255, False),
]

DEFAULT_CASES = [
    ("CURRENT_TIMESTAMP(3)", "CURRENT_TIMESTAMP", True),     # N7
    ("CURRENT_TIMESTAMP", "CURRENT_TIMESTAMP", True),
    ("now()", "now()", True),
    ("''", "", True),
    (None, None, True),
    ("CURRENT_TIMESTAMP(3)", "CURRENT_TIMESTAMP(6)", True),  # N7 folds precision
    ("'CURRENT_TIMESTAMP'", "CURRENT_TIMESTAMP", False),    # literal != function
    ("NULL", None, True),                                   # N9
    ("0", "1", False),
]


def _fixture_findings(migration_text: str, mysql_ddl: str = FIXTURE_MYSQL,
                      pg_ddl: str = FIXTURE_PG) -> dict[str, list[dict]]:
    batata, _ = parse_migration_sources([("fixture.rs", migration_text)])
    return {
        "mysql": compare_dialect("mysql", parse_mysql(mysql_ddl), batata["mysql"]),
        "pg": compare_dialect("pg", parse_postgres(pg_ddl), batata["pg"]),
    }


def _real_coverage_problems() -> list[str]:
    """Coverage reconciliation over the real migrations (empty when clean)."""
    try:
        _upstream, batata, sources, problems = load_schemas()
    except (OSError, MigrationParseError):
        return ["<could not read the repository migrations>"]
    return list(problems) + coverage_problems(batata, sources)


def _real_stale_rows() -> list[str]:
    """Ledger rows of the real schema that are no longer observed."""
    try:
        upstream, batata, _sources, _problems = load_schemas()
    except (OSError, MigrationParseError):
        return ["<could not read the repository migrations>"]
    observed = set()
    for dialect in ("mysql", "pg"):
        observed |= {f["key"] for f in compare_dialect(dialect, upstream[dialect],
                                                        batata[dialect])}
    return LEDGER.stale(observed)


def _rationale_problems(mysql_ddl: str | None = None,
                        pg_ddl: str | None = None) -> list[str]:
    """Run the D3/D4/D5 rationale check over the pinned upstream DDL.

    Either side may be overridden with mutated text so the check itself can be
    falsified: the mutants below make upstream agree with itself and require the
    check to notice.
    """
    try:
        mysql_text = (mysql_ddl if mysql_ddl is not None
                      else (CONF_DIR / "mysql-schema.sql").read_text(encoding="utf-8"))
        pg_text = (pg_ddl if pg_ddl is not None
                   else (CONF_DIR / "pg-schema.sql").read_text(encoding="utf-8"))
    except OSError:
        return ["<could not read the pinned upstream DDL>"]
    return upstream_conflict_problems(
        {"mysql": parse_mysql(mysql_text), "pg": parse_postgres(pg_text)})


def self_test() -> int:
    cases: list[tuple[str, bool, str]] = []

    def record(label: str, ok: bool, detail: str = "") -> None:
        cases.append((label, bool(ok), detail))

    for dialect, up_typ, up_auto, bt_typ, bt_auto, length, equal in NORMALIZER_CASES:
        try:
            up_col = {"typ": up_typ, "length": length, "auto": up_auto}
            bt_col = {"typ": bt_typ, "length": length, "auto": bt_auto}
            same = canon(dialect, up_col) == canon(dialect, bt_col)
            record(f"normalizer {dialect} {up_typ!r}{'(auto)' if up_auto else ''} == "
                   f"{bt_typ!r}{'(auto)' if bt_auto else ''}: {equal}",
                   same is equal,
                   f"{canon(dialect, up_col)} vs {canon(dialect, bt_col)}")
        except Exception as error:  # noqa: BLE001 - self test must not crash
            record(f"normalizer {dialect} {up_typ!r} == {bt_typ!r}: {equal}",
                   False, str(error))

    for up, bt, equal in DEFAULT_CASES:
        got_up, got_bt = norm_default(up), norm_default(bt)
        record(f"default {up!r} vs {bt!r}: {equal}", (got_up == got_bt) is equal,
               f"{got_up!r} vs {got_bt!r}")

    clean = _fixture_findings(FIXTURE_MIGRATION)
    record("clean fixture has no divergence on either dialect",
           not clean["mysql"] and not clean["pg"],
           f"mysql={[f['kind'] for f in clean['mysql']]} "
           f"pg={[f['kind'] for f in clean['pg']]}")

    # Mutants on the Batata side: each must surface exactly the expected kind.
    mutants = [
        ("varchar width change is caught",
         ("pg", FIXTURE_MIGRATION.replace("FixtureTable::GroupId, 128",
                                          "FixtureTable::GroupId, 255"), None),
         "pg", "type"),
        ("dropped NOT NULL is caught",
         ("mysql", FIXTURE_MIGRATION.replace(
             "string_len(FixtureTable::DataId, 255).not_null()",
             "string_len_null(FixtureTable::DataId, 255)"), None),
         "mysql", "nullability"),
        ("changed DEFAULT is caught",
         ("mysql", FIXTURE_MIGRATION.replace(".default(0)", ".default(1)"), None),
         "mysql", "default"),
        ("renamed index is caught as name drift, not missing+extra",
         ("mysql", FIXTURE_MIGRATION.replace('.name("idx_gmt_create")',
                                             '.name("idx_fixture_created")'), None),
         "mysql", "index_name"),
        ("dropped index is caught as missing and as extra",
         ("mysql", FIXTURE_MIGRATION.replace(
             '                    .name("idx_gmt_create")\n'
             '                    .table(FixtureTable::Table)\n'
             '                    .col(FixtureTable::GmtCreate)\n',
             '                    .name("idx_gmt_create_v2")\n'
             '                    .table(FixtureTable::Table)\n'), None),
         "mysql", "index_missing"),
    ]
    for label, (_dialect, text, _unused), dialect, kind in mutants:
        found = _fixture_findings(text)
        kinds = {f["kind"] for f in found[dialect]}
        record(f"mutant: {label}", kind in kinds, f"got {sorted(kinds)}")

    # A nested-paren modifier before .not_null() must not swallow .not_null().
    # This regressed when the modifier chain was matched with \([^)]*\).
    reordered = FIXTURE_MIGRATION.replace(
        "                        date_time(FixtureTable::GmtCreate)\n"
        "                            .not_null()\n"
        "                            .default(Expr::current_timestamp()),",
        "                        date_time(FixtureTable::GmtCreate)\n"
        "                            .default(Expr::current_timestamp())\n"
        "                            .not_null(),",
    )
    record("mutant: nested-paren modifier before .not_null() is parsed",
           reordered != FIXTURE_MIGRATION
           and not any(_fixture_findings(reordered)[d]
                       for d in ("mysql", "pg")),
           str({d: [f['kind'] for f in _fixture_findings(reordered)[d]]
                for d in ("mysql", "pg")}))
    dropped_nn = reordered.replace(
        "                            .default(Expr::current_timestamp())\n"
        "                            .not_null(),",
        "                            .default(Expr::current_timestamp()),",
    )
    record("mutant: reordered chain still catches dropped NOT NULL",
           dropped_nn != reordered
           and all("nullability" in {f["kind"] for f in _fixture_findings(dropped_nn)[d]}
                   for d in ("mysql", "pg")),
           str({d: [f['kind'] for f in _fixture_findings(dropped_nn)[d]]
                for d in ("mysql", "pg")}))

    # Mutants on the upstream side: an explicit precision must NOT be folded
    # away even though DEFAULT CURRENT_TIMESTAMP(n) is (N6 vs N7).
    precision_mutants = [
        ("mysql explicit datetime(3) is caught while its DEFAULT folds",
         "mysql",
         FIXTURE_MYSQL.replace("`gmt_create` datetime NOT NULL DEFAULT CURRENT_TIMESTAMP",
                              "`gmt_create` datetime(3) NOT NULL DEFAULT CURRENT_TIMESTAMP(3)")),
        ("pg explicit timestamp(3) is caught while its DEFAULT folds",
         "pg",
         FIXTURE_PG.replace('"gmt_create" timestamp NOT NULL DEFAULT CURRENT_TIMESTAMP',
                            '"gmt_create" timestamp(3) NOT NULL DEFAULT CURRENT_TIMESTAMP')),
    ]
    for label, dialect, ddl in precision_mutants:
        found = _fixture_findings(FIXTURE_MIGRATION,
                                  mysql_ddl=ddl if dialect == "mysql" else FIXTURE_MYSQL,
                                  pg_ddl=ddl if dialect == "pg" else FIXTURE_PG)
        rows = [f for f in found[dialect] if f["subject"] == "fixture_table.gmt_create"]
        record(f"mutant: {label}",
               [f["kind"] for f in rows] == ["type"], f"got {rows}")

    try:
        _fixture_findings(FIXTURE_MIGRATION.replace(
            "big_integer(FixtureTable::Id)", "huge_integer(FixtureTable::Id)"))
        record("mutant: unknown helper is a hard error", False, "accepted unknown helper")
    except MigrationParseError:
        record("mutant: unknown helper is a hard error", True)

    # An anonymous Index::create() must be reported, never skipped.
    nameless = FIXTURE_MIGRATION.replace('                    .name("idx_gmt_create")\n', "")
    _, problems = parse_migration_sources([("fixture.rs", nameless)])
    record("mutant: nameless index is reported",
           any("without a name/table pair" in p for p in problems), str(problems))

    # Coverage reconciliation must notice a `.col(` the parser did not read.
    unseen = FIXTURE_MIGRATION.replace(
        "big_integer(FixtureTable::Id)", "WeirdType(FixtureTable::Id)")
    batata, _ = parse_migration_sources([("fixture.rs", unseen)])
    problems = coverage_problems(batata, [("fixture.rs", unseen)])
    record("coverage reconciliation reports an unread .col()",
           any("textual .col( calls" in p for p in problems), str(problems))

    # Upstream DDL coverage: a gate that silently drops an unrecognized
    # constraint, statement or index expression would compare a schema it
    # never read.  Each mutant must be reported, not skipped.
    upstream_coverage_mutants = [
        ("mysql CHECK constraint is reported",
         "mysql", FIXTURE_MYSQL, "    KEY `idx_gmt_create` (`gmt_create`)",
         "    CHECK (`flag` >= 0),\n    KEY `idx_gmt_create` (`gmt_create`)",
         "unparsed line in table fixture_table"),
        ("mysql index key prefix is reported",
         "mysql", FIXTURE_MYSQL, "KEY `idx_gmt_create` (`gmt_create`)",
         "KEY `idx_gmt_create` (`gmt_create`(10))",
         "unparsed index column expression"),
        ("mysql statement outside CREATE TABLE is reported",
         "mysql", FIXTURE_MYSQL, ") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;",
         ") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;\n"
         "ALTER TABLE `fixture_table` ADD COLUMN `x` int;",
         "unparsed statement outside CREATE TABLE"),
        ("pg CHECK constraint is reported",
         "pg", FIXTURE_PG, '  "flag" int4 NOT NULL DEFAULT 0',
         '  "flag" int4 NOT NULL DEFAULT 0,\n  CHECK ("flag" >= 0)',
         "unparsed table constraint"),
        ("pg index key prefix is reported",
         "pg", FIXTURE_PG,
         'CREATE INDEX "idx_gmt_create" ON "fixture_table" USING btree ("gmt_create" ASC);',
         'CREATE INDEX "idx_gmt_create" ON "fixture_table" USING btree ("gmt_create"(10) ASC);',
         "unparsed index column expression"),
        ("pg statement outside CREATE TABLE is reported",
         "pg", FIXTURE_PG,
         'ALTER TABLE "fixture_table" ADD CONSTRAINT "fixture_table_pkey" PRIMARY KEY ("id");',
         'ALTER TABLE "fixture_table" ADD CONSTRAINT "fixture_table_pkey" PRIMARY KEY ("id");\n'
         'ALTER TABLE "fixture_table" ADD COLUMN "x" int;',
         "unparsed statement outside CREATE TABLE"),
    ]
    for label, dialect, text, anchor, replacement, expected in upstream_coverage_mutants:
        if text.count(anchor) != 1:
            record(f"mutant: {label}", False,
                   f"anchor {anchor!r} occurs {text.count(anchor)}x, not once")
            continue
        mutated = text.replace(anchor, replacement)
        parser = parse_mysql_with_coverage if dialect == "mysql" else parse_postgres_with_coverage
        _schema, problems = parser(mutated)
        record(f"mutant: {label}", any(expected in p for p in problems), str(problems))

    # Index names are compared as a multiset, not a set: duplicating an index
    # name on the same shape must be a finding even though the name sets match.
    duplicate_index = FIXTURE_MIGRATION.replace(
        "        Ok(())",
        '        manager\n'
        '            .create_index(\n'
        '                Index::create()\n'
        '                    .name("idx_gmt_create")\n'
        '                    .table(FixtureTable::Table)\n'
        '                    .col(FixtureTable::GmtCreate)\n'
        '                    .if_not_exists()\n'
        '                    .to_owned(),\n'
        '            )\n'
        '            .await?;\n'
        '        Ok(())',
    )
    dup_found = _fixture_findings(duplicate_index)
    record("mutant: duplicate index name on the same shape is caught",
           all([f["kind"] for f in dup_found[d]] == ["index_name"]
               for d in ("mysql", "pg")),
           str({d: [f["kind"] for f in dup_found[d]] for d in ("mysql", "pg")}))

    record("coverage reconciliation is clean on the real migrations",
           not _real_coverage_problems(), "")
    record("snake() matches heck for the identifiers in use",
           [snake(n) for n in ("GmtCreate", "DataId", "TaskKey", "CDesc",
                               "AiResourceSearchDocument", "SrcIp")]
           == ["gmt_create", "data_id", "task_key", "c_desc",
               "ai_resource_search_document", "src_ip"])

    # Ledger mechanics.  Two divergences are provoked at once so the mechanics
    # are exercised on a set, not on a single key: a divergence missing from the
    # ledger must fail, and a ledger row that matches nothing must fail too.
    # Both halves are needed — otherwise a forgotten row would look like a pass.
    mutated = FIXTURE_MYSQL.replace("`flag` int NOT NULL DEFAULT 0",
                                    "`flag` int NOT NULL DEFAULT 7").replace(
        "`group_id` varchar(128) DEFAULT NULL", "`group_id` varchar(256) DEFAULT NULL")
    findings = compare_dialect(
        "mysql", parse_mysql(mutated),
        parse_migration_sources([("f.rs", FIXTURE_MIGRATION)])[0]["mysql"],
    )
    observed = {f["key"] for f in findings}
    record("comparator emits every provoked divergence",
           observed == {"mysql:default:fixture_table.flag",
                        "mysql:type:fixture_table.group_id"},
           str(sorted(observed)))

    partial = Ledger({"mysql:type:fixture_table.group_id": (ACCEPTED, "row")})
    record("ledger flags a divergence it does not list",
           [f["kind"] for f in partial.unledgered(findings)] == ["default"],
           str([f["kind"] for f in partial.unledgered(findings)]))

    complete = {"mysql:default:fixture_table.flag": (ACCEPTED, "row"),
                "mysql:type:fixture_table.group_id": (ACCEPTED, "row")}
    full = Ledger(dict(complete))
    record("ledger reports the row it stopped observing",
           Ledger(dict(complete, **{"mysql:default:gone": (ACCEPTED, "row")})).stale(observed)
           == ["mysql:default:gone"],
           str(Ledger(dict(complete, **{"mysql:default:gone": (ACCEPTED, "row")})).stale(observed)))
    record("ledger is clean when every row is observed", not full.stale(observed),
           str(full.stale(observed)))
    record("the real ledger has no stale row", not _real_stale_rows(), "")

    # D3/D4/D5 are ACCEPTED on the ground that upstream Nacos' own two DDLs
    # disagree with each other, so no uniform Batata schema can match both.
    # That is a claim about the pinned reference files rather than an opinion,
    # so it is asserted here -- and then falsified clause by clause, to prove
    # the assertion is capable of failing instead of passing by construction.
    try:
        pinned_mysql = (CONF_DIR / "mysql-schema.sql").read_text(encoding="utf-8")
        pinned_pg = (CONF_DIR / "pg-schema.sql").read_text(encoding="utf-8")
    except OSError as error:
        pinned_mysql = pinned_pg = ""
        record("the pinned upstream DDL is readable", False, str(error))
    record("the D3/D4/D5 rationales still describe the pinned upstream DDL",
           not _rationale_problems(pinned_mysql, pinned_pg),
           str(_rationale_problems(pinned_mysql, pinned_pg)))

    rationale_mutants = [
        # (label, overridden side, expected substrings, expected problem count)
        ("upstream PG adopting upstream MySQL's group_id width invalidates D4",
         "pg_ddl", '"group_id" varchar(255) ,', '"group_id" varchar(128) ,',
         ("config_info.group_id", "D4 is stale"), 1),
        ("upstream PG adopting upstream MySQL's encrypted_data_key type "
         "invalidates D5",
         "pg_ddl", '"encrypted_data_key" text  NOT NULL\n',
         '"encrypted_data_key" varchar(1024)  NOT NULL\n',
         ("config_info.encrypted_data_key", "D5 is stale"), 1),
        ("upstream MySQL stopping the index-name reuse invalidates D3",
         "mysql_ddl", "KEY `idx_gmt_modified` (`gmt_modified`),",
         "KEY `idx_his_gmt_modified` (`gmt_modified`),",
         ("no longer reuses",), 1),
        ("upstream PG reusing an index name breaks the namespace argument and "
         "the gray naming at once",
         "pg_ddl", 'CREATE INDEX "idx_gmt_modified_gray" ON "config_info_gray"',
         'CREATE INDEX "idx_gmt_modified" ON "config_info_gray"',
         ("schema-global namespace",
          "upstream now agrees on the name of config_info_gray"), 2),
        ("upstream adopting upstream's name for the roles index invalidates D3",
         "pg_ddl", 'CREATE UNIQUE INDEX "uk_username_role" ON "roles"',
         'CREATE UNIQUE INDEX "idx_user_role" ON "roles"',
         ("upstream now agrees on the name of roles",), 1),
    ]
    for label, side, anchor, replacement, expected, count in rationale_mutants:
        text = pinned_pg if side == "pg_ddl" else pinned_mysql
        if text.count(anchor) != 1:
            record(f"mutant: {label}", False,
                   f"anchor {anchor!r} occurs {text.count(anchor)}x, not once")
            continue
        mutated = text.replace(anchor, replacement)
        found = _rationale_problems(**{side: mutated})
        record(f"mutant: {label}",
               len(found) == count and all(any(e in p for p in found) for e in expected),
               f"got {found}")

    record("baseline doc documents the gate", BASELINE_DOC.is_file()
           and "nacos_schema_diff.py" in BASELINE_DOC.read_text(encoding="utf-8"))
    # Index-shape and index-name keys carry extra colons inside the token
    # (`mysql:index_name:his_config_info:-(gmt_modified)`), so the check is on
    # the prefix, not on a strict three-part split.
    record("ledger keys are well formed",
           all(re.match(r"^(mysql|pg):[a-z_]+:.+$", key) for key in LEDGER.rows))
    record("ledger statuses are known",
           all(status in (ACCEPTED, PLANNED) for status, _ in LEDGER.rows.values()))

    failed = 0
    for label, ok, detail in cases:
        if ok:
            print(f"[PASS] {label}")
        else:
            failed += 1
            print(f"[FAIL] {label}{(': ' + detail) if detail else ''}")
    print(f"self-test: {len(cases) - failed}/{len(cases)} passed")
    if failed:
        return 1
    print(PASS_MARKER)
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--check", action="store_true",
                        help="compare both dialects and gate on the ledger")
    parser.add_argument("--list", action="store_true",
                        help="print the ledger and which rows are observed")
    parser.add_argument("--self-test", action="store_true",
                        help="run normalization fixtures and comparator mutants")
    args = parser.parse_args(argv[1:])
    if args.self_test:
        return self_test()
    if args.check:
        return check()
    if args.list:
        return list_ledger()
    parser.print_help()
    return 3


if __name__ == "__main__":
    sys.exit(main(sys.argv))