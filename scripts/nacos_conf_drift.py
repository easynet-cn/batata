#!/usr/bin/env python3
"""Guard the pinned Nacos reference config under docs/compat/nacos/conf.

The synced files are recorded by SHA-256 in UPSTREAM_PIN.txt together with the
upstream commit they came from.

  --check-refs       deterministic: verify local reference bytes against the pin
                     (no upstream checkout needed; wired into regression.sh)
  --check-upstream   manual: verify the pin is still upstream HEAD and that the
                     pinned blobs exist; set NACOS_SRC to the source checkout
  --self-test        fixtures + shell/doc wiring guards

Exit code 0 = ok, 1 = drift or broken wiring, 3 = no mode selected.
"""
from __future__ import annotations

import argparse
import hashlib
import os
import re
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
PIN_FILE = ROOT / "docs" / "compat" / "nacos" / "conf" / "UPSTREAM_PIN.txt"
REF_DIR = PIN_FILE.parent
UPSTREAM_PATHS = {
    "application.properties": "distribution/conf/application.properties",
    "cluster.conf.example": "distribution/conf/cluster.conf.example",
    "1.4.0-ipv6_support-update.sql": (
        "distribution/conf/1.4.0-ipv6_support-update.sql"
    ),
    "mysql-schema.sql": (
        "plugin-default-impl/nacos-default-datasource-plugin/"
        "nacos-datasource-plugin-mysql/src/main/resources/META-INF/"
        "mysql-schema.sql"
    ),
    "mysql-upgrade-visibility-permission-resource.sql": (
        "plugin-default-impl/nacos-default-datasource-plugin/"
        "nacos-datasource-plugin-mysql/src/main/resources/META-INF/"
        "mysql-upgrade-visibility-permission-resource.sql"
    ),
    "pg-schema.sql": (
        "plugin-default-impl/nacos-default-datasource-plugin/"
        "nacos-datasource-plugin-postgresql/src/main/resources/META-INF/"
        "pg-schema.sql"
    ),
    "pg-grant-nacos-readwrite.sql": (
        "plugin-default-impl/nacos-default-datasource-plugin/"
        "nacos-datasource-plugin-postgresql/src/main/resources/META-INF/"
        "pg-grant-nacos-readwrite.sql"
    ),
    "pg-upgrade-null-tenant-id.sql": (
        "plugin-default-impl/nacos-default-datasource-plugin/"
        "nacos-datasource-plugin-postgresql/src/main/resources/META-INF/"
        "pg-upgrade-null-tenant-id.sql"
    ),
    "pg-upgrade-visibility-permission-resource.sql": (
        "plugin-default-impl/nacos-default-datasource-plugin/"
        "nacos-datasource-plugin-postgresql/src/main/resources/META-INF/"
        "pg-upgrade-visibility-permission-resource.sql"
    ),
}
COMMIT_RE = re.compile(r"^[0-9a-f]{40}$")
DIGEST_RE = re.compile(r"^[0-9a-f]{64}$")
PASS_MARKER = "SELF-TEST PASS: nacos conf pin and drift wiring intact"
REF_MARKER = "NACOS CONF PIN OK"


def parse_pin(text: str) -> tuple[str, dict[str, str]]:
    """Parse commit=<40 hex> and sha256.<name>=<64 hex> lines; reject surprises."""
    commit: str | None = None
    digests: dict[str, str] = {}
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        if line.startswith("commit="):
            value = line.split("=", 1)[1]
            if commit is not None or not COMMIT_RE.fullmatch(value):
                raise ValueError(f"invalid commit line: {raw}")
            commit = value
        elif line.startswith("sha256."):
            key, sep, value = line[len("sha256."):].partition("=")
            if not sep or not key or key in digests or not DIGEST_RE.fullmatch(value):
                raise ValueError(f"invalid sha256 line: {raw}")
            digests[key] = value
        else:
            raise ValueError(f"unexpected pin line: {raw}")
    if commit is None or not digests:
        raise ValueError("pin file lacks commit or digests")
    return commit, digests


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(65536), b""):
            digest.update(block)
    return digest.hexdigest()


def digest_matches(actual: str, expected: str) -> bool:
    return actual == expected


def mismatches(pin_digests: dict[str, str], ref_dir: Path = REF_DIR) -> list[str]:
    problems: list[str] = []
    for name in sorted(UPSTREAM_PATHS):
        expected = pin_digests.get(name)
        path = ref_dir / name
        if expected is None:
            problems.append(f"{name}: no pinned digest")
        elif not path.is_file():
            problems.append(f"{name}: missing file")
        else:
            actual = sha256_file(path)
            if not digest_matches(actual, expected):
                problems.append(f"{name}: digest {actual} != pinned {expected}")
    for name in sorted(set(pin_digests) - set(UPSTREAM_PATHS)):
        problems.append(f"{name}: pinned digest has no upstream mapping")
    return problems


def upstream_moved(pin: str, head: str) -> bool:
    return pin.strip() != head.strip()


def load_pin() -> tuple[str, dict[str, str]] | None:
    try:
        return parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    except (OSError, ValueError) as error:
        print(f"nacos_conf_drift: invalid pin file: {error}", file=sys.stderr)
        return None


def check_refs() -> int:
    pin = load_pin()
    if pin is None:
        return 1
    commit, digests = pin
    bad = mismatches(digests)
    if bad:
        for line in bad:
            print(f"[FAIL] {line}")
        return 1
    print(f"{REF_MARKER}: {len(UPSTREAM_PATHS)} files match pinned digests ({commit})")
    return 0


def check_upstream(src: Path) -> int:
    pin = load_pin()
    if pin is None:
        return 1
    commit, _ = pin
    try:
        head = subprocess.run(
            ["git", "-C", str(src), "rev-parse", "HEAD"],
            check=True, capture_output=True, text=True,
        ).stdout.strip()
    except (OSError, subprocess.CalledProcessError) as error:
        print(f"nacos_conf_drift: cannot read upstream HEAD: {error}", file=sys.stderr)
        return 1

    failed = 0
    if upstream_moved(commit, head):
        print(f"[FAIL] upstream HEAD {head} != pin {commit}; review and re-pin")
        failed = 1
    for name, upstream_path in sorted(UPSTREAM_PATHS.items()):
        try:
            subprocess.run(
                ["git", "-C", str(src), "cat-file", "-e", f"{commit}:{upstream_path}"],
                check=True, capture_output=True,
            )
        except (OSError, subprocess.CalledProcessError):
            print(f"[FAIL] pinned commit lacks {name}: {upstream_path}")
            failed = 1
    if not failed:
        print(f"NACOS UPSTREAM AT PIN: {head}")
    return failed


def self_test() -> int:
    cases: list[tuple[str, bool, str]] = []

    def record(label: str, ok: bool, detail: str = "") -> None:
        cases.append((label, bool(ok), detail))

    fixture_names = [
        "application.properties",
        "cluster.conf.example",
        "1.4.0-ipv6_support-update.sql",
        "mysql-schema.sql",
        "mysql-upgrade-visibility-permission-resource.sql",
        "pg-schema.sql",
        "pg-grant-nacos-readwrite.sql",
        "pg-upgrade-null-tenant-id.sql",
        "pg-upgrade-visibility-permission-resource.sql",
    ]
    fixture = "\n".join(
        ["commit=" + "a" * 40]
        + [f"sha256.{name}={str(index) * 64}"
           for index, name in enumerate(fixture_names, start=1)]
    )
    try:
        commit, digests = parse_pin(fixture)
        record("parse_pin reads full commit and digests",
               commit == "a" * 40 and len(digests) == len(fixture_names))
    except ValueError as error:
        record("parse_pin reads full commit and digests", False, str(error))

    bad_pins = {
        "short commit": "commit=" + "a" * 8 + "\nsha256.a=" + "0" * 64,
        "short digest": "commit=" + "a" * 40 + "\nsha256.a=" + "0" * 8,
        "duplicate digest": (
            "commit=" + "a" * 40 + "\nsha256.a=" + "0" * 64
            + "\nsha256.a=" + "1" * 64
        ),
        "unexpected line": "commit=" + "a" * 40 + "\nextra=1",
    }
    for label, text in bad_pins.items():
        try:
            parse_pin(text)
            record(f"parse_pin rejects {label}", False, "accepted invalid pin")
        except ValueError:
            record(f"parse_pin rejects {label}", True)

    record("digest comparison is exact",
           not digest_matches("0" * 64, "0" * 8 + "1" * 56)
           and digest_matches("f" * 64, "f" * 64))

    with tempfile.TemporaryDirectory() as temp:
        ref_dir = Path(temp)
        for name in UPSTREAM_PATHS:
            (ref_dir / name).write_bytes(b"baseline")
        expected = {name: sha256_file(ref_dir / name) for name in UPSTREAM_PATHS}
        record("clean fixture has no mismatches", not mismatches(expected, ref_dir))
        (ref_dir / "pg-schema.sql").write_bytes(b"drifted")
        bad = mismatches(expected, ref_dir)
        record("changed file is reported",
               len(bad) == 1 and bad[0].startswith("pg-schema.sql: digest "),
               str(bad))
        (ref_dir / "application.properties").unlink()
        bad = mismatches(expected, ref_dir)
        record("missing file is reported",
               "application.properties: missing file" in bad, str(bad))

    record("upstream_moved detects tail difference",
           upstream_moved("a" * 40, "a" * 8 + "b" * 32)
           and not upstream_moved("a" * 40, "a" * 40))

    pin_commit = ""
    try:
        pin_commit, on_disk = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
        record("on-disk pin covers every tracked file",
               set(on_disk) == set(UPSTREAM_PATHS))
    except (OSError, ValueError) as error:
        record("on-disk pin covers every tracked file", False, str(error))
    record("upstream path map covers every reference file",
           set(UPSTREAM_PATHS) == {
               "application.properties",
               "cluster.conf.example",
               "1.4.0-ipv6_support-update.sql",
               "mysql-schema.sql",
               "mysql-upgrade-visibility-permission-resource.sql",
               "pg-schema.sql",
               "pg-grant-nacos-readwrite.sql",
               "pg-upgrade-null-tenant-id.sql",
               "pg-upgrade-visibility-permission-resource.sql",
           })

    check_body = (ROOT / "scripts" / "regression.sh").read_text(encoding="utf-8")
    for token in (
        'nacos_conf_drift.py" --self-test',
        'nacos_conf_drift.py" --check-refs',
        "check-nacos-drift.log",
        "nacos_conf_drift self-test failed",
        "nacos reference files drifted from pin",
        REF_MARKER,
    ):
        record(f"stage_check wires {token}", token in check_body)

    readme = (ROOT / "scripts" / "README.md").read_text(encoding="utf-8")
    record("scripts README documents the guard", "nacos_conf_drift.py" in readme)

    mapping = (ROOT / "docs" / "compat" / "nacos" / "config-mapping.md").read_text(
        encoding="utf-8"
    )
    for token in ("UPSTREAM_PIN.txt", "--check-upstream", pin_commit):
        record(f"config-mapping documents {token}", bool(token) and token in mapping)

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
    parser.add_argument("--self-test", action="store_true",
                        help="run pin fixtures and shell/doc wiring guards")
    parser.add_argument("--check-refs", action="store_true",
                        help="verify reference bytes against the recorded pin")
    parser.add_argument("--check-upstream", action="store_true",
                        help="verify the pin still matches the local upstream HEAD")
    parser.add_argument("--nacos-src",
                        default=os.environ.get(
                            "NACOS_SRC",
                            str(Path.home() / "work/github/easynet-cn/nacos"),
                        ),
                        help="upstream Nacos source checkout (default: $NACOS_SRC)")
    args = parser.parse_args(argv[1:])
    if args.self_test:
        return self_test()
    if args.check_refs:
        return check_refs()
    if args.check_upstream:
        return check_upstream(Path(args.nacos_src))
    parser.print_help()
    return 3


if __name__ == "__main__":
    sys.exit(main(sys.argv))
