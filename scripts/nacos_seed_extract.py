#!/usr/bin/env python3
"""On-demand, read-only extraction of upstream Nacos 3.3.2 built-in AI seed archives.

Upstream Nacos git does not track ``skills-data.zip`` / ``agentspec-data.zip``:
they are baked into the published Docker image and imported at startup. Batata
does not vendor those binaries and does not import them by default (they are
optional built-in AI example assets, not a protocol contract).

This helper extracts the archives from a **locally available** pinned image into
an operator-chosen directory and fails closed on SHA-256 mismatch against
``docs/compat/nacos/seed/UPSTREAM_SEED_PIN.txt``. It never pulls an image,
never writes into the repository, and is not part of the server startup path.
"""
from __future__ import annotations

import argparse
import hashlib
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parent.parent
PIN_FILE = ROOT / "docs" / "compat" / "nacos" / "seed" / "UPSTREAM_SEED_PIN.txt"
CONF_PIN = ROOT / "docs" / "compat" / "nacos" / "conf" / "UPSTREAM_PIN.txt"
HEX64 = re.compile(r"^[0-9a-f]{64}$")
SAFE_NAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]*$")


def _safe_name(name: str) -> str:
    if not SAFE_NAME.match(name) or name in (".", ".."):
        raise ValueError(f"unsafe archive name: {name!r}")
    return name


def parse_pin(text: str) -> dict:
    fields: dict[str, str] = {}
    archives: list[dict] = []
    current: dict | None = None
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        key, sep, value = line.partition("=")
        if not sep:
            raise ValueError(f"malformed pin line: {line!r}")
        key, value = key.strip(), value.strip()
        if key == "archive":
            current = {"name": _safe_name(value)}
            archives.append(current)
        elif key in ("sha256", "entries") and current is not None:
            current[key] = value
        elif current is None:
            fields[key] = value
        else:
            raise ValueError(f"unexpected pin key inside archive block: {key!r}")
    if not fields or not archives:
        raise ValueError("pin is missing fields or archive entries")
    return {"fields": fields, "archives": archives}


def validate_pin(pin: dict) -> list[str]:
    problems: list[str] = []
    f = pin["fields"]
    for key in ("upstream_commit", "image_ref", "image_digest", "image_path",
                "startup_script", "runtime_path"):
        if not f.get(key):
            problems.append(f"missing pin field {key}")
    if not re.match(r"^[0-9a-f]{40}$", f.get("upstream_commit", "")):
        problems.append("invalid upstream_commit")
    if not f.get("image_digest", "").startswith("sha256:") or \
            not HEX64.match(f.get("image_digest", "")[7:]):
        problems.append("invalid image_digest")
    if len(pin["archives"]) != 2:
        problems.append("expected exactly 2 upstream seed archives")
    for a in pin["archives"]:
        if not HEX64.match(a.get("sha256", "")):
            problems.append(f"invalid sha256 for {a['name']}")
        if not str(a.get("entries", "")).isdigit():
            problems.append(f"invalid entry count for {a['name']}")
    if CONF_PIN.exists():
        conf_commit = re.search(r"[0-9a-f]{40}", CONF_PIN.read_text(encoding="utf-8"))
        if conf_commit and conf_commit.group(0) != f.get("upstream_commit"):
            problems.append("seed pin commit differs from conf/UPSTREAM_PIN.txt")
    return problems


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def verify(out_dir: Path, pin: dict) -> list[str]:
    errors: list[str] = []
    for a in pin["archives"]:
        path = out_dir / a["name"]
        if not path.is_file():
            errors.append(f"missing archive: {a['name']}")
            continue
        actual = sha256_file(path)
        if actual != a["sha256"]:
            errors.append(f"sha256 mismatch for {a['name']}: "
                          f"expected {a['sha256']}, got {actual}")
    return errors


def extract_plan(podman: str, image: str, image_path: str,
                 names: list[str], out_dir: Path) -> list[list[str]]:
    """Return argv lists (never shell strings) for create / cp / rm."""
    return [
        [podman, "create", "--entrypoint", "/bin/true", image],
        *[[podman, "cp", f"__CID__:{image_path}/{_safe_name(n)}",
           str(out_dir / _safe_name(n))] for n in names],
        [podman, "rm", "-f", "__CID__"],
    ]


def _subst(argv: list[str], cid: str) -> list[str]:
    return [x.replace("__CID__", cid) for x in argv]


def extract(podman: str, pin: dict, out_dir: Path, image: str) -> int:
    f = pin["fields"]
    names = [a["name"] for a in pin["archives"]]
    out_dir.mkdir(parents=True, exist_ok=True)
    plan = extract_plan(podman, image, f["image_path"], names, out_dir)
    cid = ""
    try:
        proc = subprocess.run(plan[0], capture_output=True, text=True)
        if proc.returncode != 0:
            print(f"extract failed: {proc.stderr.strip()[:400]}", file=sys.stderr)
            return 1
        cid = proc.stdout.strip().splitlines()[-1]
        if not re.match(r"^[0-9a-f]{12,64}$", cid):
            print(f"unexpected container id: {cid!r}", file=sys.stderr)
            return 1
        for step in plan[1:-1]:
            argv = _subst(step, cid)
            proc = subprocess.run(argv, capture_output=True, text=True)
            if proc.returncode != 0:
                print(f"extract failed: {proc.stderr.strip()[:400]}", file=sys.stderr)
                return 1
        errors = verify(out_dir, pin)
        if errors:
            for err in errors:
                print(f"SEED PIN FAIL: {err}", file=sys.stderr)
            return 1
        print(f"SEED EXTRACT OK: {len(names)} archive(s) verified in {out_dir}")
        return 0
    finally:
        if cid:
            rm = _subst(plan[-1], cid)
            subprocess.run(rm, capture_output=True, text=True)


def self_test() -> int:
    checks = 0

    def ok(cond: bool, label: str) -> None:
        nonlocal checks
        if not cond:
            raise AssertionError(f"self-test failed: {label}")
        checks += 1

    pin = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    ok(validate_pin(pin) == [], "real seed pin validates")
    ok(len(pin["archives"]) == 2
       and {a["name"] for a in pin["archives"]} == {"skills-data.zip", "agentspec-data.zip"},
       "expected archive names")
    ok(pin["fields"]["image_digest"].startswith("sha256:"), "image digest pinned")

    # Hermetic verify fixture.
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp)
        for a in pin["archives"]:
            (out / a["name"]).write_bytes(b"content-" + a["name"].encode())
            a["sha256"] = hashlib.sha256((out / a["name"]).read_bytes()).hexdigest()
        ok(verify(out, pin) == [], "valid archives verify")
        (out / pin["archives"][0]["name"]).write_bytes(b"tampered")
        errs = verify(out, pin)
        ok(len(errs) == 1 and "sha256 mismatch" in errs[0], "mutant: tampered archive fails")
        (out / pin["archives"][0]["name"]).unlink()
        errs = verify(out, pin)
        ok(len(errs) == 1 and "missing archive" in errs[0], "mutant: missing archive fails")

    # Pin validation mutants.
    bad = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    bad["fields"]["upstream_commit"] = "0" * 40
    ok(any("differs from conf" in e for e in validate_pin(bad)), "mutant: commit skew caught")
    bad2 = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    bad2["archives"][0]["sha256"] = "deadbeef"
    ok(any("invalid sha256" in e for e in validate_pin(bad2)), "mutant: bad sha caught")
    bad3 = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    bad3["archives"].pop()
    ok(any("exactly 2" in e for e in validate_pin(bad3)), "mutant: dropped archive caught")

    # Identifier / argv safety.
    for name in ("", "../x", "a/b", ".."):
        try:
            _safe_name(name)
        except ValueError:
            checks += 1
        else:
            raise AssertionError(f"unsafe archive name accepted: {name!r}")
    plan = extract_plan("podman", pin["fields"]["image_ref"],
                        pin["fields"]["image_path"],
                        [a["name"] for a in pin["archives"]], Path("/tmp/out"))
    ok(len(plan) == 4 and all(isinstance(x, list) for x in plan), "argv plan shape")
    ok(plan[0][:3] == ["podman", "create", "--entrypoint"]
       and plan[0][-1] == pin["fields"]["image_ref"], "create uses pinned image")
    ok(plan[1][1] == "cp" and f":{pin['fields']['image_path']}/" in plan[1][2],
       "cp uses pinned image path")
    ok(plan[-1][1:3] == ["rm", "-f"], "cleanup removes temporary container")
    ok(_subst(plan[1], "abc123") == [
        plan[1][0], "cp",
        f"abc123:{pin['fields']['image_path']}/skills-data.zip",
        plan[1][3],
    ], "container id substitutes inside cp source path")

    print(f"SELF-TEST PASS: nacos seed provenance ({checks} cases)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--self-test", action="store_true")
    mode.add_argument("--check-pin", action="store_true",
                      help="validate the checked-in provenance pin")
    mode.add_argument("--out", type=Path, help="extract pinned archives into this directory")
    parser.add_argument("--image", default=None,
                        help="override locally available image (default: pinned image_ref)")
    parser.add_argument("--podman", default="podman")
    args = parser.parse_args(argv)

    pin = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    if args.self_test:
        return self_test()
    problems = validate_pin(pin)
    if problems:
        for p in problems:
            print(f"SEED PIN FAIL: {p}", file=sys.stderr)
        return 1
    if args.check_pin:
        print("SEED PIN OK: upstream seed archives are not git-tracked; provenance verified")
        return 0
    return extract(args.podman, pin, args.out,
                   args.image or pin["fields"]["image_ref"])


if __name__ == "__main__":
    sys.exit(main())
