#!/usr/bin/env python3
"""Read-only database access for the yudao compatibility harness.

Two callers share this module:
  - export_db.py (collection phase): dumps batata_<batch> / nacos_<batch>
    into snapshot.json + dump.sql before the compose stack goes down;
  - analyze_yudao.py (post-hoc phase, --mode live): reads the same tables
    directly from the still-running batch databases.

No writes are ever issued. Every query is a SELECT or a logical dump.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path
from typing import Any

# Registration-centre + seed tables only. The yudao business database and the
# in-memory services/instances store are deliberately out of scope.
TABLES = (
    "config_info",
    "his_config_info",
    "config_info_gray",
    "config_tags_relation",
    "tenant_info",
    "users",
    "roles",
    "permissions",
)

DEFAULT_CREDENTIALS = {
    ("mysql", "batata"): ("batata", "batata"),
    ("mysql", "nacos"): ("nacos", "nacos"),
    ("postgres", "batata"): ("batata", "batata"),
    ("postgres", "nacos"): ("nacos", "devterry"),
}


def run_cmd(argv: list[str]) -> str:
    proc = subprocess.run(argv, capture_output=True, text=True, errors="replace")
    if proc.returncode != 0:
        raise RuntimeError(
            f"command failed ({proc.returncode}): {' '.join(argv)}\n{proc.stderr[-2000:]}"
        )
    return proc.stdout


class ComposeDb:
    """Read-only client for a database inside a podman-compose service."""

    def __init__(self, compose_file: str | Path, compose_env: str | Path,
                 service: str, dialect: str, db_name: str,
                 user: str | None = None, password: str | None = None,
                 kind: str | None = None) -> None:
        if dialect not in ("mysql", "postgres"):
            raise ValueError(f"unsupported dialect: {dialect}")
        self.compose_file = str(compose_file)
        self.compose_env = str(compose_env)
        self.service = service
        self.dialect = dialect
        self.db_name = db_name
        chosen_kind = kind or ("nacos" if db_name.startswith("nacos_") else "batata")
        default_user, default_password = DEFAULT_CREDENTIALS[(dialect, chosen_kind)]
        self.user = user or default_user
        self.password = password or default_password

    def exec_cmd(self, argv: list[str]) -> str:
        prefix = [
            "podman", "compose", "--env-file", self.compose_env,
            "-f", self.compose_file, "exec", "-T", self.service,
        ]
        return run_cmd(prefix + argv)

    def query_lines(self, sql: str) -> list[str]:
        sql = sql.strip().rstrip(";")
        if self.dialect == "mysql":
            argv = ["mysql", "-N", "-B", "--raw",
                    f"-u{self.user}", f"-p{self.password}", self.db_name, "-e", sql]
        else:
            argv = ["psql", "-X", "-A", "-t", "-v", "ON_ERROR_STOP=1",
                    "-U", self.user, "-d", self.db_name, "-c", sql]
        return [line for line in self.exec_cmd(argv).splitlines() if line.strip()]

    def table_columns(self, table: str) -> list[str]:
        if self.dialect == "mysql":
            sql = ("SELECT COLUMN_NAME FROM information_schema.COLUMNS "
                   f"WHERE TABLE_SCHEMA = '{self.db_name}' AND TABLE_NAME = '{table}' "
                   "ORDER BY ORDINAL_POSITION")
        else:
            sql = ("SELECT column_name FROM information_schema.columns "
                   f"WHERE table_schema = 'public' AND table_name = '{table}' "
                   "ORDER BY ordinal_position")
        return self.query_lines(sql)

    def table_rows(self, table: str) -> list[dict[str, Any]]:
        cols = self.table_columns(table)
        if not cols:
            return []
        if self.dialect == "mysql":
            expr = ", ".join(f"'{c}', `{c}`" for c in cols)
            sql = f"SELECT JSON_OBJECT({expr}) FROM `{table}`"
        else:
            sql = f'SELECT row_to_json(t)::text FROM "{table}" t'
        rows: list[dict[str, Any]] = []
        for line in self.query_lines(sql):
            obj = json.loads(line)
            if not isinstance(obj, dict):
                raise ValueError(f"expected JSON object row in {table}: {line[:200]}")
            rows.append(obj)
        return rows

    def snapshot(self, tables: tuple[str, ...] = TABLES) -> dict[str, Any]:
        return {
            "dialect": self.dialect,
            "db_name": self.db_name,
            "compose_service": self.service,
            "kind": "nacos" if self.db_name.startswith("nacos_") else "batata",
            "tables": {t: self.table_rows(t) for t in tables},
        }

    def dump(self) -> str:
        if self.dialect == "mysql":
            argv = ["mysqldump", "--single-transaction", "--no-tablespaces",
                    f"-u{self.user}", f"-p{self.password}", self.db_name]
        else:
            argv = ["pg_dump", "-U", self.user, "-d", self.db_name]
        return self.exec_cmd(argv)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def export_batch(compose_file: Path, compose_env: Path, service: str,
                 dialect: str, db_name: str, out_dir: Path,
                 kind: str | None = None) -> dict[str, Any]:
    """Write snapshot.json + dump.sql + manifest.json; return manifest."""
    out_dir.mkdir(parents=True, exist_ok=True)
    db = ComposeDb(compose_file, compose_env, service, dialect, db_name, kind=kind)
    snap = db.snapshot()
    snap_path = out_dir / "snapshot.json"
    snap_path.write_text(json.dumps(snap, indent=2, sort_keys=True, ensure_ascii=False),
                         encoding="utf-8")
    dump_text = db.dump()
    dump_path = out_dir / "dump.sql"
    dump_path.write_text(dump_text, encoding="utf-8")
    manifest = {
        "dialect": dialect,
        "db_name": db_name,
        "compose_service": service,
        "snapshot": snap_path.name,
        "snapshot_sha256": sha256_file(snap_path),
        "dump": dump_path.name,
        "dump_sha256": sha256_file(dump_path),
        "row_counts": {t: len(rows) for t, rows in snap["tables"].items()},
    }
    (out_dir / "manifest.json").write_text(
        json.dumps(manifest, indent=2, sort_keys=True), encoding="utf-8"
    )
    return manifest


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--compose-file", required=True)
    ap.add_argument("--compose-env", required=True)
    ap.add_argument("--service", required=True)
    ap.add_argument("--dialect", required=True, choices=("mysql", "postgres"))
    ap.add_argument("--db-name", required=True)
    ap.add_argument("--kind", choices=("batata", "nacos"))
    ap.add_argument("--out", required=True, help="output directory")
    args = ap.parse_args(argv)
    manifest = export_batch(
        Path(args.compose_file), Path(args.compose_env), args.service,
        args.dialect, args.db_name, Path(args.out), args.kind,
    )
    print(json.dumps(manifest, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
