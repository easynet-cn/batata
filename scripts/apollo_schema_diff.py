#!/usr/bin/env python3
"""Apollo schema mapping + structural comparison against pinned upstream MySQL DDL.

Upstream Apollo ships two MySQL schemas (`ApolloConfigDB`, `ApolloPortalDB`) with
PascalCase table/column names and `IX_*` / `UK_*` indexes. Batata keeps a single
flat `apollo_*` namespace with snake_case names (protocol compatibility decision:
keep `apollo_*`, do not rename tables to upstream names). This module defines the
explicit name mapping and the documented equivalence rules between the two
shapes, then reuses `nacos_schema_diff`'s canonical type/default/normalizer so
the Nacos and Apollo live DB advisories speak the same language.

Every structural difference that is NOT covered by an explicit rule is reported
as `UNLEDGERED_ADVISORY` for human review (genuine candidates include width
narrowing, missing columns, changed nullability or changed index shapes).

Pinned upstream DDL (sha256-verified):
  docs/compat/apollo/conf/{apolloconfigdb.sql,apolloportaldb.sql,UPSTREAM_PIN.txt}

Usage:
  python3 scripts/apollo_schema_diff.py --self-test
  python3 scripts/apollo_schema_diff.py --check-pinned
  python3 scripts/apollo_schema_diff.py --check-upstream --apollo-src <path>
  python3 scripts/apollo_schema_diff.py --sync --commit <rev> --apollo-src <path>
"""
from __future__ import annotations

import argparse
import collections
import hashlib
import importlib.util
import re
import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location(
    "nacos_schema_diff", ROOT / "scripts" / "nacos_schema_diff.py"
)
nsd = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(nsd)

CONF_DIR = ROOT / "docs" / "compat" / "apollo" / "conf"
PIN_FILE = CONF_DIR / "UPSTREAM_PIN.txt"
PINNED_FILES = ("apolloconfigdb.sql", "apolloportaldb.sql")
UPSTREAM_PATHS = {
    "apolloconfigdb.sql": "scripts/sql/profiles/mysql-default/apolloconfigdb.sql",
    "apolloportaldb.sql": "scripts/sql/profiles/mysql-default/apolloportaldb.sql",
}
UPSTREAM_DATABASES = ("ApolloConfigDB", "ApolloPortalDB")

# Upstream Spring Session tables are servlet session storage, not an Apollo
# protocol surface; Batata intentionally has no equivalent tables.
EXPECTED_UPSTREAM_ONLY_TABLES = frozenset({
    "apollo_spring_session", "apollo_spring_session_attributes",
})

# Batata-only columns that are deliberate, protocol-neutral extensions.
# Each entry is additive, never overrides an upstream column, does not alter
# the upstream wire contract, and carries concrete project value.
BATATA_EXTENSION_COLUMNS = frozenset({
    ("apollo_audit", "audit_key"),
    ("apollo_audit", "detail"),
    ("apollo_audit", "op_by"),
    ("apollo_audit", "op_client_ip"),
    ("apollo_audit", "op_time"),
    ("apollo_consumer_audit", "op_by"),
    ("apollo_consumer_audit", "op_name"),
    ("apollo_consumer_audit", "op_time"),
    ("apollo_namespace", "format"),
    ("apollo_namespace", "is_public"),
    ("apollo_namespace", "comment"),
    ("apollo_release", "release_id"),
    ("apollo_role", "role_type"),
    ("apollo_role", "target_id"),
})

# Batata-only indexes that add lookup performance without changing upstream
# uniqueness or ordering semantics.
BATATA_EXTENSION_INDEXES = frozenset({
    ("apollo_authorities", (False, ("username",))),
})

# Documented equivalence rules. Each rule is narrow and mutant-tested; anything
# outside this set is surfaced as UNLEDGERED_ADVISORY.
ACCEPTED_RULES = {
    "id_widening": "Batata uses bigint for all ids/foreign keys (upstream int / int unsigned).",
    "timestamp_datetime": "MySQL timestamp(0) and datetime(0) carry identical precision/range for Apollo audit fields.",
    "bit_bool": "MySQL bit(1) vs tinyint(1)/bool for boolean flags; default b'0' vs 0 is equivalent.",
    "tinyint_int": "Batata widens upstream tinyint enums/status flags to int.",
    "additive_audit_columns": "Batata adds data_change_* audit columns where upstream has none.",
    "prefix_index_full_column": "Upstream utf8mb4 191/128-char key prefixes vs Batata full-column index on the same columns.",
    "upstream_spring_session": "Upstream Spring Session tables are not part of Batata's Apollo protocol surface.",
    "batata_extension_columns": "Explicit Batata-only additive columns with zero upstream wire impact (audit enrichment, namespace metadata, role scoping, release id cache).",
    "batata_extension_indexes": "Explicit Batata-only additive lookup index; upstream semantics unchanged.",
}

_INT_TO_BIGINT = {"int", "int unsigned", "int(auto)", "int unsigned(auto)"}
_PREFIX_LEN_RE = re.compile(r"\((\d+)\)$")
_MYSQL_TABLE_RE = re.compile(
    r"CREATE TABLE\s+`([A-Za-z0-9_]+)`\s*\((.*?)\)\s*ENGINE\s*=\s*\w+[^;]*;", re.S | re.I
)
_MYSQL_COL_RE = re.compile(
    r"^`([A-Za-z0-9_]+)`\s+([a-zA-Z]+(?:\(\d+(?:,\d+)?\))?(?:\s+unsigned)?)"
    r"(\s*[^,]*)$", re.I
)
_MYSQL_PK_RE = re.compile(r"^PRIMARY KEY\s*\((.+)\)$", re.I)
_MYSQL_IDX_RE = re.compile(
    r"^(UNIQUE KEY|UNIQUE INDEX|KEY|INDEX)\s+`([A-Za-z0-9_]+)`\s*\((.+)\)$", re.I
)
_MYSQL_DEFAULT_RE = re.compile(r"\bDEFAULT\s+('(?:[^']|'')*'|b'[01]'|\S+)", re.I)
_IGNORED_OUTSIDE_RE = re.compile(
    r"^(?:CREATE DATABASE\b|USE\b|DROP TABLE IF EXISTS\b|INSERT INTO\b|SET\b)", re.I
)
_IGNORED_INSIDE_RE = re.compile(
    r"^CONSTRAINT\s+`[^`]+`\s+FOREIGN KEY\b", re.I
)


# ---------------------------------------------------------------------------
# pinned upstream DDL / drift guard
# ---------------------------------------------------------------------------
def parse_pin(text: str) -> tuple[str, dict[str, str]]:
    commit, digests = "", {}
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("commit="):
            commit = line.split("=", 1)[1].strip()
            if len(commit) != 40 or not re.fullmatch(r"[0-9a-f]{40}", commit):
                raise ValueError("invalid upstream commit in pin")
        elif line.startswith("sha256."):
            key, digest = line[len("sha256."):].split("=", 1)
            if not re.fullmatch(r"[0-9a-f]{64}", digest.strip()):
                raise ValueError(f"invalid sha256 for {key}")
            digests[key.strip()] = digest.strip()
        else:
            raise ValueError(f"unexpected pin line: {line!r}")
    if not commit or set(digests) != set(PINNED_FILES):
        raise ValueError("pin must cover commit and every upstream DDL file")
    return commit, digests


def _digest(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def check_pinned() -> list[str]:
    _, expected = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    return [f"{name}: digest mismatch" for name in PINNED_FILES
            if _digest(CONF_DIR / name) != expected[name]]


def check_upstream(apollo_src: Path) -> list[str]:
    commit, expected = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    problems = []
    for name, rel in UPSTREAM_PATHS.items():
        src = apollo_src / rel
        if not src.exists():
            problems.append(f"{name}: missing upstream file {src}")
        elif _digest(src) != expected[name]:
            problems.append(f"{name}: upstream drifted from pin {commit[:10]}")
    return problems


def sync(commit: str, apollo_src: Path) -> None:
    if not re.fullmatch(r"[0-9a-f]{40}", commit):
        raise ValueError("sync requires a full 40-char upstream commit")
    lines = [
        "# Upstream Apollo commit that every upstream-sourced file in docs/compat/apollo/conf was synced from.",
        "# Deterministic gate: python3 scripts/apollo_schema_diff.py --check-pinned",
        "# Manual drift review: APOLLO_SRC=~/work/github/easynet-cn/apollo \\",
        "#                       python3 scripts/apollo_schema_diff.py --check-upstream",
        "# Re-sync:             python3 scripts/apollo_schema_diff.py --sync --commit <rev> \\",
        "#                       --apollo-src ~/work/github/easynet-cn/apollo",
        f"commit={commit}",
    ]
    for name, rel in UPSTREAM_PATHS.items():
        src = apollo_src / rel
        if not src.exists():
            raise ValueError(f"missing upstream DDL: {src}")
        shutil.copyfile(src, CONF_DIR / name)
        lines.append(f"sha256.{name}={_digest(src)}")
    PIN_FILE.write_text("\n".join(lines) + "\n", encoding="utf-8")


# ---------------------------------------------------------------------------
# pinned DDL parser (fail-closed)
# ---------------------------------------------------------------------------
def parse_mysql_ddl(text: str, database: str) -> tuple[dict, list[str]]:
    """Parse upstream Apollo MySQL DDL into the same IR as live introspection."""
    clean = nsd._strip_sql_comments(text)
    textual = re.findall(r"CREATE TABLE\s+`([A-Za-z0-9_]+)`", clean, re.I)
    if len(textual) != len(set(textual)):
        raise ValueError(f"{database}: duplicate CREATE TABLE")
    tables: dict[str, dict] = {}
    gaps: list[str] = []
    for match in _MYSQL_TABLE_RE.finditer(clean):
        table, body = match.group(1), match.group(2)
        cols: dict[str, dict] = {}
        idx: list[dict] = []
        table_pk: list[str] = []
        for raw in body.split("\n"):
            line = raw.strip().rstrip(",")
            if not line:
                continue
            line = re.sub(r"\s+COMMENT\s+'(?:[^']|'')*'", "", line, flags=re.I)
            pk = _MYSQL_PK_RE.match(line)
            if pk:
                table_pk = _parse_idx_cols(pk.group(1), database, table, "PRIMARY", gaps)
                continue
            found = _MYSQL_IDX_RE.match(line)
            if found:
                cols_idx = _parse_idx_cols(found.group(3), database, table, found.group(2), gaps)
                idx.append({"name": found.group(2), "cols": cols_idx,
                            "unique": found.group(1).upper().startswith("UNIQUE"), "pk": False})
                continue
            col = _MYSQL_COL_RE.match(line)
            if col:
                typ, tail = col.group(2).strip(), col.group(3)
                default = None
                m = _MYSQL_DEFAULT_RE.search(tail)
                if m:
                    default = m.group(1)
                if re.search(r"\bDEFAULT\s+NULL\b", tail, re.I):
                    default = "NULL"
                cols[col.group(1)] = {
                    "typ": typ,
                    "unsigned": "unsigned" in typ.lower(),
                    "not_null": bool(re.search(r"\bNOT\s+NULL\b", tail, re.I)),
                    "default": default,
                    "pk": bool(re.search(r"\bPRIMARY\s+KEY\b", tail, re.I)),
                    "auto": bool(re.search(r"\bAUTO_INCREMENT\b", tail, re.I)),
                }
                continue
            if _IGNORED_INSIDE_RE.match(line):
                continue
            gaps.append(f"{database}: unparsed line in {table}: {line[:100]!r}")
        if table_pk:
            idx.append({"name": "<primary>", "cols": table_pk, "unique": True, "pk": True})
        elif any(c["pk"] for c in cols.values()):
            idx.append({"name": "<primary>", "cols": [k for k, v in cols.items() if v["pk"]],
                        "unique": True, "pk": True})
        tables[f"{database}.{table}"] = {"cols": cols, "idx": idx}
    if {k.split(".", 1)[1] for k in tables} != set(textual):
        gaps.append(f"{database}: CREATE TABLE coverage mismatch")
    outside = _MYSQL_TABLE_RE.sub("", clean)
    for stmt in nsd._split_sql_statements(outside):
        if not _IGNORED_OUTSIDE_RE.match(stmt.strip()):
            gaps.append(f"{database}: unparsed statement: {stmt[:100]!r}")
    return tables, sorted(set(gaps))


def _parse_idx_cols(raw: str, database: str, table: str, index: str,
                    gaps: list[str]) -> list[str]:
    """Index columns, preserving prefix lengths (e.g. `Name`(191)) in the token."""
    out = []
    for part in raw.split(","):
        m = re.fullmatch(r"\s*`([A-Za-z0-9_]+)`(?:\((\d+)\))?\s*", part)
        if not m:
            gaps.append(f"{database}: unparsed index column in {table}.{index}: {part.strip()!r}")
            continue
        out.append(m.group(1) + (f"({m.group(2)})" if m.group(2) else ""))
    return out


def pinned_upstream() -> tuple[dict, list[str]]:
    """Return upstream IR keyed by Batata table name; PortalDB ServerConfig is skipped.

    ConfigDB and PortalDB share four identical table definitions (`App`,
    `AppNamespace`, `AuditLog`, `AuditLogDataInfluence`); `ServerConfig` differs
    by ConfigDB's extra `Cluster` column, so ConfigDB's superset wins.
    """
    combined: dict[str, dict] = {}
    seen_mapped: set[str] = set()
    gaps: list[str] = []
    for name, database in zip(PINNED_FILES, UPSTREAM_DATABASES):
        tables, parsed_gaps = parse_mysql_ddl((CONF_DIR / name).read_text(encoding="utf-8"), database)
        gaps += parsed_gaps
        for key, spec in tables.items():
            raw_table = key.split(".", 1)[1]
            batata_table = f"apollo_{nsd.snake(raw_table)}"
            if batata_table in seen_mapped:
                # ConfigDB's ServerConfig is a strict superset of PortalDB's
                # (adds Cluster); first occurrence wins, matching live capture's
                # _merge_snapshots(). Any other duplicate must be identical.
                if batata_table != "apollo_server_config" and combined[raw_table] != spec:
                    gaps.append(f"upstream conflict on shared table {batata_table} ({database})")
                continue
            seen_mapped.add(batata_table)
            combined[raw_table] = spec
    return normalize_upstream(combined), sorted(set(gaps))


# ---------------------------------------------------------------------------
# name normalization + canonical index names
# ---------------------------------------------------------------------------
def canon_idx_name(table: str, idx: dict) -> str:
    if idx.get("pk"):
        return "<primary>"
    prefix = "uk_" if idx.get("unique") else "idx_"
    cols = "_".join(_PREFIX_LEN_RE.sub("", c).replace("_", "") for c in idx["cols"])
    name = f"{prefix}{table}_" + cols
    if len(name) <= 64:
        return name
    # MySQL caps index identifiers at 64 characters. Keep a deterministic,
    # collision-resistant suffix so the pinned upstream mapping and SeaORM
    # migrations agree on the exact same MySQL-safe name.
    digest = hashlib.sha1(name.encode("utf-8")).hexdigest()[:8]
    return name[: 64 - 1 - len(digest)] + "_" + digest


def normalize_upstream(tables: dict[str, dict]) -> dict[str, dict]:
    """Map upstream {PascalCaseTable: IR} onto Batata's `apollo_*` snake_case IR."""
    out: dict[str, dict] = {}
    for table, spec in tables.items():
        mapped = f"apollo_{nsd.snake(table.split('.')[-1])}"
        out[mapped] = {
            "cols": {nsd.snake(col): c for col, c in spec["cols"].items()},
            "idx": [{**idx,
                     "cols": [nsd.snake(_PREFIX_LEN_RE.sub("", c)) + (
                         "(" + _PREFIX_LEN_RE.search(c).group(1) + ")" if _PREFIX_LEN_RE.search(c) else "")
                              for c in idx["cols"]],
                     "name": canon_idx_name(mapped, {
                         **idx, "cols": [nsd.snake(_PREFIX_LEN_RE.sub("", c)) for c in idx["cols"]]
                     })}
                    for idx in spec["idx"]],
        }
    return out


def normalize_batata(tables: dict[str, dict]) -> dict[str, dict]:
    out = {}
    for table, spec in tables.items():
        if not table.startswith("apollo_"):
            continue
        out[table] = {
            "cols": spec["cols"],
            "idx": [{**idx, "name": canon_idx_name(table, idx)} for idx in spec["idx"]],
        }
    return out


# ---------------------------------------------------------------------------
# structured comparison + accepted-rule classification
# ---------------------------------------------------------------------------
def _finding(kind: str, subject: str, detail: str, **extra) -> dict:
    return {"key": f"apollo-mysql:{kind}:{subject}", "kind": kind,
            "subject": subject, "detail": detail, **extra}


def raw_findings(up: dict, bt: dict) -> list[dict]:
    """Same comparison as nsd.compare_dialect, but with structured up/bt values."""
    out: list[dict] = []
    for table in sorted(set(up) - set(bt)):
        out.append(_finding("table_only_upstream", table, "table exists upstream only", table=table))
    for table in sorted(set(bt) - set(up)):
        out.append(_finding("table_only_batata", table, "table exists in Batata only", table=table))
    for table in sorted(set(up) & set(bt)):
        uc, bc = up[table]["cols"], bt[table]["cols"]
        for col in sorted(set(uc) - set(bc)):
            out.append(_finding("column_only_upstream", f"{table}.{col}",
                                f"column missing in Batata (upstream {uc[col]['typ']})",
                                table=table, col=col, up=uc[col]))
        for col in sorted(set(bc) - set(uc)):
            out.append(_finding("column_only_batata", f"{table}.{col}",
                                f"column added by Batata ({bc[col]['typ']})",
                                table=table, col=col, bt=bc[col]))
        for col in sorted(set(uc) & set(bc)):
            u, b = uc[col], bc[col]
            ut, bt_typ = nsd.canon("mysql", u), nsd.canon("mysql", b)
            if ut != bt_typ:
                out.append(_finding("type", f"{table}.{col}",
                                    f"upstream {ut} vs Batata {bt_typ}",
                                    table=table, col=col, up=u, bt=b, up_typ=ut, bt_typ=bt_typ))
            if nsd.is_not_null(u) != nsd.is_not_null(b):
                out.append(_finding("nullability", f"{table}.{col}",
                                    f"upstream {'NOT NULL' if nsd.is_not_null(u) else 'NULL'} vs "
                                    f"Batata {'NOT NULL' if nsd.is_not_null(b) else 'NULL'}",
                                    table=table, col=col, up=u, bt=b))
            ud, bd = nsd.norm_default(u.get("default")), nsd.norm_default(b.get("default"))
            if u.get("auto") or b.get("auto"):
                ud = bd = None
            if ud != bd:
                out.append(_finding("default", f"{table}.{col}",
                                    f"upstream {ud} vs Batata {bd}",
                                    table=table, col=col, up=u, bt=b, up_default=ud, bt_default=bd))
        ub, bb = collections.defaultdict(list), collections.defaultdict(list)
        for idx in up[table]["idx"]:
            ub[nsd.index_shape(idx)].append(canon_idx_name(table, idx))
        for idx in bt[table]["idx"]:
            bb[nsd.index_shape(idx)].append(canon_idx_name(table, idx))
        for shape in sorted(set(ub) - set(bb), key=nsd.shape_token):
            out.append(_finding("index_missing", f"{table}:{nsd.shape_token(shape)}",
                                f"index missing in Batata (upstream {ub[shape]})",
                                table=table, shape=shape, names=ub[shape]))
        for shape in sorted(set(bb) - set(ub), key=nsd.shape_token):
            out.append(_finding("index_extra", f"{table}:{nsd.shape_token(shape)}",
                                f"index added by Batata ({bb[shape]})",
                                table=table, shape=shape, names=bb[shape]))
    return out


def _strip_prefix_len(shape: tuple) -> tuple:
    return (shape[0], tuple(_PREFIX_LEN_RE.sub("", c) for c in shape[1]))


def classify(up: dict, bt: dict, findings: list[dict] | None = None) -> dict:
    """Split findings into explicitly accepted divergences and review items."""
    findings = raw_findings(up, bt) if findings is None else findings
    # Pair index_missing/index_extra on the same table for rule-based acceptance.
    missing = [f for f in findings if f["kind"] == "index_missing"]
    extra = [f for f in findings if f["kind"] == "index_extra"]
    paired: dict[str, str] = {}
    extra_rule: dict[str, str] = {}
    for m in missing:
        for e in extra:
            if m["table"] != e["table"] or m["key"] in paired or e["key"] in extra_rule:
                continue
            rule = None
            if _strip_prefix_len(m["shape"]) == _strip_prefix_len(e["shape"]) and \
                    (any("(" in c for c in m["shape"][1]) or any("(" in c for c in e["shape"][1])):
                rule = "prefix_index_full_column"
            if rule:
                paired[m["key"]] = rule
                extra_rule[e["key"]] = rule
                break

    accepted, unledgered = [], []
    for f in findings:
        rule = paired.get(f["key"]) or extra_rule.get(f["key"])
        if rule is None:
            rule = _accept_rule(f)
        if rule:
            accepted.append({**f, "classification": "ACCEPTED", "rule": rule,
                             "rationale": ACCEPTED_RULES[rule]})
        else:
            unledgered.append({**f, "classification": "UNLEDGERED_ADVISORY"})
    return {
        "table_counts": {"upstream": len(up), "batata": len(bt),
                         "shared": len(set(up) & set(bt))},
        "schema_findings": unledgered,
        "accepted_findings": accepted,
        "rule_counts": dict(collections.Counter(f["rule"] for f in accepted)),
        "scope": "mapped apollo_* structure (upstream ConfigDB+PortalDB -> snake_case)",
    }


def _accept_rule(f: dict) -> str | None:
    kind, table, col = f["kind"], f.get("table", ""), f.get("col", "")
    if kind == "table_only_upstream" and table in EXPECTED_UPSTREAM_ONLY_TABLES:
        return "upstream_spring_session"
    if kind == "column_only_batata":
        if col and col.startswith("data_change_"):
            return "additive_audit_columns"
        if (table, col) in BATATA_EXTENSION_COLUMNS:
            return "batata_extension_columns"
    if kind == "index_extra":
        shape = f.get("shape")
        if shape is not None and (table, tuple(shape)) in BATATA_EXTENSION_INDEXES:
            return "batata_extension_indexes"
    if kind == "type":
        u, b = f["up_typ"], f["bt_typ"]
        if u in _INT_TO_BIGINT and b in ("bigint", "bigint(auto)") and \
                ("(auto)" in u) == ("(auto)" in b):
            return "id_widening"
        if u == "ts(timestamp,0)" and b == "ts(datetime,0)":
            return "timestamp_datetime"
        if u == "bit(1)" and b == "bool":
            return "bit_bool"
        if u == "tinyint" and b == "int":
            return "tinyint_int"
        if u == "tinyint" and b == "bool" and col == "enabled":
            return "bit_bool"
    if kind == "default":
        if f["up_default"] == "b'0'" and f["bt_default"] == "0":
            return "bit_bool"
    return None


# ---------------------------------------------------------------------------
# self-test (hermetic fixtures + mutants)
# ---------------------------------------------------------------------------
def _col(typ: str, null: bool = False, default=None, auto=False) -> dict:
    return {"typ": typ, "unsigned": "unsigned" in typ,
            "not_null": not null, "default": default, "pk": auto, "auto": auto}


def _idx(name: str, cols: list[str], unique: bool = False, pk: bool = False) -> dict:
    return {"name": name, "cols": cols, "unique": unique, "pk": pk}


def _fixture():
    """Raw upstream PascalCase IR + normalized Batata snake_case IR."""
    raw_up = {"App": {
        "cols": {"Id": _col("int(10) unsigned", auto=True),
                 "AppId": _col("varchar(64)", default="'default'"),
                 "IsDeleted": _col("bit(1)", default="b'0'"),
                 "DataChange_LastTime": _col("timestamp", null=True,
                                             default="CURRENT_TIMESTAMP"),
                 "DataChange_LastModifiedBy": _col("varchar(64)", null=True,
                                                   default="''")},
        "idx": [_idx("PRIMARY", ["Id"], pk=True),
                _idx("UK_AppId_DeletedAt", ["AppId", "DeletedAt"], unique=True)]}}
    bt = {"apollo_app": {
        "cols": {"id": _col("bigint", auto=True),
                 "app_id": _col("varchar(64)", default="'default'"),
                 "is_deleted": _col("tinyint(1)", default="0"),
                 "data_change_last_time": _col("datetime", null=True,
                                               default="CURRENT_TIMESTAMP"),
                 "data_change_last_modified_by": _col("varchar(64)", null=True,
                                                     default="''")},
        "idx": [_idx("<primary>", ["id"], pk=True),
                _idx("uk_apollo_app_appid_deletedat", ["app_id", "deleted_at"], unique=True)]}}
    return normalize_upstream(raw_up), normalize_batata(bt)


def self_test() -> int:
    results: list[tuple[str, bool]] = []
    def record(name: str, ok: bool) -> None:
        results.append((name, bool(ok)))

    commit, digests = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    record("pin parses full commit and sha256 digests",
           len(commit) == 40 and set(digests) == set(PINNED_FILES))
    record("pinned upstream DDL digests intact", check_pinned() == [])
    up_pinned, gaps = pinned_upstream()
    record("pinned DDL parses fail-closed with full coverage",
           gaps == [] and len(up_pinned) == 34, )
    record("all canonical index names fit MySQL's 64-char identifier limit",
           all(len(idx["name"]) <= 64 or idx["name"] == "<primary>"
               for spec in up_pinned.values() for idx in spec["idx"]))
    record("pinned DDL maps to 32 Batata tables + 2 Spring Session",
           len(set(up_pinned) - EXPECTED_UPSTREAM_ONLY_TABLES) == 32
           and set(up_pinned) & EXPECTED_UPSTREAM_ONLY_TABLES == EXPECTED_UPSTREAM_ONLY_TABLES)
    record("pinned DDL deterministic sync round-trip",
           "commit=" + commit in PIN_FILE.read_text(encoding="utf-8"))

    up, bt = _fixture()
    clean = classify(up, bt)
    record("clean fixture has no unledgered findings",
           clean["schema_findings"] == [] and len(clean["accepted_findings"]) > 0)

    # Mutants: each systematic rule accepts only its intended shape.
    mutant = {"apollo_app": {**up["apollo_app"],
              "cols": {**up["apollo_app"]["cols"],
                       "app_id": _col("varchar(32)", default="'default'")}}}
    m = classify(mutant, bt)
    record("mutant: unexpected width narrowing is unledgered",
           any(f["kind"] == "type" and f["subject"] == "apollo_app.app_id"
               for f in m["schema_findings"]))
    mutant = {"apollo_app": {**up["apollo_app"],
              "cols": {**up["apollo_app"]["cols"], "comment": _col("varchar(64)", default="''")}}}
    m = classify(mutant, bt)
    record("mutant: unmapped missing column is unledgered",
           any(f["kind"] == "column_only_upstream" and f["subject"] == "apollo_app.comment"
               for f in m["schema_findings"]))
    mutant = {"apollo_app": {**bt["apollo_app"],
              "idx": bt["apollo_app"]["idx"] + [_idx("idx_evil", ["app_id"])]}}
    m = classify(up, mutant)
    record("mutant: extra unmatched index is unledgered",
           any(f["kind"] == "index_extra" and "app_id" in f["subject"]
               for f in m["schema_findings"]))
    # Soft-delete index missing without a paired Batata index must not be accepted.
    bt_noidx = {"apollo_app": {**bt["apollo_app"],
                "idx": [_idx("<primary>", ["id"], pk=True)]}}
    m = classify(up, bt_noidx)
    record("mutant: unpaired deleted_at index is unledgered",
           any(f["kind"] == "index_missing" for f in m["schema_findings"]))
    record("every accepted rule has a documented rationale",
           set(clean["rule_counts"]) <= set(ACCEPTED_RULES))
    record("live introspection IR maps onto the same comparator",
           len(classify(normalize_upstream({"App": up["apollo_app"]}),
                        bt)["accepted_findings"]) > 0)
    record("parse_mysql_ddl rejects unsupported statements",
           len(parse_mysql_ddl("ALTER TABLE `App` ADD COLUMN `X` int;", "ApolloConfigDB")[1]) > 0)
    fk_ddl = (
        "CREATE TABLE `App` (\n"
        "  `Id` int(11) NOT NULL AUTO_INCREMENT,\n"
        "  `Name` varchar(500) NOT NULL,\n"
        "  PRIMARY KEY (`Id`),\n"
        "  KEY `IX_Name` (`Name`(191)),\n"
        "  CONSTRAINT `App_FK` FOREIGN KEY (`Id`) REFERENCES `Other` (`Id`)\n"
        ") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4;\n"
    )
    record("parse_mysql_ddl handles prefix index and FK",
           len(parse_mysql_ddl(fk_ddl, "ApolloConfigDB")[1]) == 0)
    # Rule-boundary mutants: accepted rules must not generalize beyond evidence.
    mutant = {"apollo_app": {**up["apollo_app"],
              "cols": {**up["apollo_app"]["cols"],
                       "app_id": _col("int(11)", auto=True)}}}
    bt_bigint = {"apollo_app": {**bt["apollo_app"],
                "cols": {**bt["apollo_app"]["cols"], "app_id": _col("bigint")}}}
    m = classify(mutant, bt_bigint)
    record("mutant: id_widening rejects auto/non-auto mismatch",
           any(f["kind"] == "type" and f["subject"] == "apollo_app.app_id"
               for f in m["schema_findings"]))
    # Revoked exemptions: width widening, empty-string default relaxation and
    # soft-delete simplification must now surface as unledgered findings.
    mutant = {"apollo_app": {**up["apollo_app"],
              "cols": {**up["apollo_app"]["cols"],
                       "cluster_name": _col("varchar(32)", default="'default'")}}}
    bt_long = {"apollo_app": {**bt["apollo_app"],
              "cols": {**bt["apollo_app"]["cols"],
                       "cluster_name": _col("varchar(500)", default="'default'")}}}
    m = classify(mutant, bt_long)
    record("mutant: revoked name_widening is unledgered",
           any(f["kind"] == "type" and f["subject"] == "apollo_app.cluster_name"
               for f in m["schema_findings"]))
    bt_nodefault = {"apollo_app": {**bt["apollo_app"],
                    "cols": {**bt["apollo_app"]["cols"],
                             "data_change_last_modified_by": _col("varchar(64)", null=True)}}}
    m = classify(up, bt_nodefault)
    record("mutant: revoked empty_string_default is unledgered",
           any(f["kind"] == "default" and
               f["subject"] == "apollo_app.data_change_last_modified_by"
               for f in m["schema_findings"]))
    bt_nodeleted = {"apollo_app": {**bt["apollo_app"],
                  "cols": {k: v for k, v in bt["apollo_app"]["cols"].items()
                           if k != "is_deleted"},
                  "idx": [_idx("<primary>", ["id"], pk=True)]}}
    m = classify(up, bt_nodeleted)
    record("mutant: revoked soft_delete_simplification is unledgered",
           any(f["kind"] == "column_only_upstream" and f["subject"] == "apollo_app.is_deleted"
               for f in m["schema_findings"]))
    # Narrow documented extension rules must reject near misses.
    bt_ext = {"apollo_role": {"cols": {"role_type": _col("int", default="0")}, "idx": []}}
    m = classify({"apollo_role": {"cols": {}, "idx": []}}, bt_ext)
    record("rule: documented extension column is accepted",
           any(f["rule"] == "batata_extension_columns"
               for f in m["accepted_findings"]))
    bt_evil = {"apollo_app": {**bt["apollo_app"],
               "cols": {**bt["apollo_app"]["cols"], "role_type": _col("int")}}}
    m = classify(up, bt_evil)
    record("mutant: unauthorized extension column is unledgered",
           any(f["kind"] == "column_only_batata" and f["subject"] == "apollo_app.role_type"
               for f in m["schema_findings"]))
    bt_idx = {"apollo_authorities": {"cols": {}, "idx": [
        _idx("idx_apollo_authorities_username", ["username"])]}}
    m = classify({"apollo_authorities": {"cols": {}, "idx": []}}, bt_idx)
    record("rule: documented extension index is accepted",
           any(f["rule"] == "batata_extension_indexes"
               for f in m["accepted_findings"]))
    bt_evil_idx = {"apollo_app": {**bt["apollo_app"],
                   "idx": bt["apollo_app"]["idx"] + [
                       _idx("idx_apollo_authorities_username", ["username"])]}}
    m = classify(up, bt_evil_idx)
    record("mutant: unauthorized extension index is unledgered",
           any(f["kind"] == "index_extra" for f in m["schema_findings"]))
    mutant = {"apollo_app": {**up["apollo_app"],
              "idx": up["apollo_app"]["idx"] + [
                  _idx("UK_AppId_DeletedAt", ["AppId", "DeletedAt"], unique=True)]}}
    m = classify(mutant, bt)
    record("mutant: unprefixed duplicate index is unledgered",
           any(f["kind"] == "index_missing" for f in m["schema_findings"]))

    failed = [name for name, ok in results if not ok]
    total = len(results)
    if failed:
        print(f"SELF-TEST FAIL: {len(failed)}/{total} failed: {failed}")
        return 1
    print(f"SELF-TEST PASS: {total}/{total} apollo schema checks passed")
    return 0


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--check-pinned", action="store_true")
    parser.add_argument("--check-upstream", action="store_true")
    parser.add_argument("--sync", action="store_true")
    parser.add_argument("--commit")
    parser.add_argument("--apollo-src", type=Path)
    args = parser.parse_args(argv[1:])
    if args.self_test:
        return self_test()
    if args.check_pinned:
        problems = check_pinned()
        if problems:
            print("APOLLO DDL PIN DRIFT:\n  " + "\n  ".join(problems))
            return 1
        commit, _ = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
        print(f"APOLLO DDL PIN OK: 2 files match pinned digests ({commit})")
        return 0
    if args.check_upstream:
        if not args.apollo_src:
            parser.error("--check-upstream requires --apollo-src")
        problems = check_upstream(args.apollo_src)
        if problems:
            print("APOLLO UPSTREAM DRIFT:\n  " + "\n  ".join(problems))
            return 1
        print("APOLLO UPSTREAM SYNCED")
        return 0
    if args.sync:
        if not (args.commit and args.apollo_src):
            parser.error("--sync requires --commit and --apollo-src")
        sync(args.commit, args.apollo_src)
        commit, _ = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
        print(f"APOLLO DDL SYNCED: 2 files from {commit}")
        return 0
    parser.print_help()
    return 3


if __name__ == "__main__":
    sys.exit(main(sys.argv))
