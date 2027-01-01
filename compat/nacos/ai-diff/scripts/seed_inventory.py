#!/usr/bin/env python3
"""Derive a metadata-only inventory of pinned upstream Nacos 3.3.2 AI seed archives.

Per decision Q1=A, Batata does NOT vendor ``skills-data.zip`` /
``agentspec-data.zip`` or their third-party content. This generator reads the
pinned archives from a locally available image (or an operator-provided
directory), verifies their SHA-256 against ``UPSTREAM_SEED_PIN.txt``, and emits
**derived metadata only**: package identity, source repo, entry count, primary
file digest, license-file names, and optional front-matter version. No archive
body text, Markdown, JSON config or binary asset is copied into the repository.

Usage:
    seed_inventory.py --self-test
    seed_inventory.py --archive-dir <dir> [--out <json>]
    seed_inventory.py --from-image [--out <json>]
    seed_inventory.py --check --archive-dir <dir>
"""
from __future__ import annotations

import argparse
import hashlib
import io
import json
import re
import sys
import tempfile
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[4]
SCRIPTS = ROOT / "scripts"
sys.path.insert(0, str(SCRIPTS))
from nacos_seed_extract import parse_pin, validate_pin, sha256_file, extract  # noqa: E402

PIN_FILE = ROOT / "docs" / "compat" / "nacos" / "seed" / "UPSTREAM_SEED_PIN.txt"
DEFAULT_OUT = ROOT / "docs" / "compat" / "nacos" / "seed" / "SEED_INVENTORY.json"
LICENSE_RE = re.compile(r"(?:^|/)(?:LICENSE|LICENCE|COPYING|OFL|[^/]*[-_]OFL)[^/]*$", re.IGNORECASE)
VERSION_RE = re.compile(r"^version:\s*([A-Za-z0-9._+-]+)\s*$", re.MULTILINE)


def _repo_and_package(entry: str) -> tuple[str, str] | None:
    """Return (source_repo, package_name) for a `github.com/<org>/<repo>/<pkg>/...` entry."""
    parts = entry.split("/")
    if len(parts) < 5 or parts[0] != "github.com":
        return None
    repo = "/".join(parts[:3])
    package = parts[3]
    if not repo or not package:
        return None
    return repo, package


def derive_archive(path: Path, archive_name: str, expected_sha: str,
                   expected_entries: int, marker: str) -> dict:
    """Derive deterministic metadata from one pinned zip without extracting it."""
    actual = sha256_file(path)
    if actual != expected_sha:
        raise ValueError(f"sha256 mismatch for {archive_name}: expected {expected_sha}, got {actual}")
    with zipfile.ZipFile(path) as zf:
        infos = zf.infolist()
        names = [i.filename for i in infos if not i.is_dir()]
        if len(names) != expected_entries:
            raise ValueError(f"entry count mismatch for {archive_name}: "
                             f"expected {expected_entries}, got {len(names)}")
        if any(n.startswith("/") or ".." in n.split("/") for n in names):
            raise ValueError(f"unsafe zip entry in {archive_name}")

        packages: dict[tuple[str, str], list[str]] = {}
        licenses: set[str] = set()
        for name in names:
            if LICENSE_RE.search(name):
                licenses.add(name)
            found = _repo_and_package(name)
            if found:
                packages.setdefault(found, []).append(name)

        records = []
        for (repo, package), entries in sorted(packages.items()):
            entries.sort()
            primary = next((n for n in entries if n.endswith("/" + marker)), None)
            digest = ""
            version = None
            if primary is not None:
                raw = zf.read(primary)
                digest = hashlib.sha256(raw).hexdigest()
                if marker == "SKILL.md":
                    head = raw[:8192].decode("utf-8", errors="replace")
                    if head.startswith("---"):
                        match = VERSION_RE.search(head.split("\n---", 1)[0])
                        if match:
                            version = match.group(1)
            pkg_licenses = sorted(n.rsplit("/", 1)[-1]
                                  for n in entries if LICENSE_RE.search(n))
            records.append({
                "package": package,
                "source_repo": repo,
                "entries": len(entries),
                "primary_sha256": digest,
                "license_files": pkg_licenses,
                **({"version": version} if version else {}),
            })
    repos: dict[str, int] = {}
    for rec in records:
        repos[rec["source_repo"]] = repos.get(rec["source_repo"], 0) + 1
    return {
        "archive": archive_name,
        "sha256": expected_sha,
        "entries": expected_entries,
        "marker": marker,
        "packages": len(records),
        "license_entries": len(licenses),
        "packages_without_license": sum(1 for r in records if not r["license_files"]),
        "source_repos": dict(sorted(repos.items())),
        "records": records,
    }


def derive(pin: dict, archive_dir: Path) -> dict:
    markers = {"skills-data.zip": "SKILL.md", "agentspec-data.zip": "manifest.json"}
    derived = []
    for a in pin["archives"]:
        name = a["name"]
        if name not in markers:
            raise ValueError(f"unexpected pinned archive: {name}")
        derived.append(derive_archive(archive_dir / name, name, a["sha256"],
                                      int(a["entries"]), markers[name]))
    return {
        "kind": "upstream-nacos-ai-seed-derived-inventory",
        "policy": "metadata-only; no third-party archive content vendored (decision Q1=A)",
        "upstream_commit": pin["fields"]["upstream_commit"],
        "image_ref": pin["fields"]["image_ref"],
        "image_digest": pin["fields"]["image_digest"],
        "archives": derived,
    }


def render(inventory: dict) -> str:
    return json.dumps(inventory, sort_keys=True, ensure_ascii=False, separators=(",", ":")) + "\n"


def self_test() -> int:
    checks = 0

    def ok(cond: bool, label: str) -> None:
        nonlocal checks
        assert cond, label
        checks += 1

    pin = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    ok(validate_pin(pin) == [], "real pin validates")
    ok(_repo_and_package("github.com/org/repo/pkg/SKILL.md")
       == ("github.com/org/repo", "pkg"), "repo and package derivation")
    ok(_repo_and_package("github.com/org/repo/SKILL.md") is None,
       "missing package segment rejected")
    ok(_repo_and_package("../outside/SKILL.md") is None,
       "non-github path rejected")
    ok(bool(LICENSE_RE.search("github.com/a/b/c/LICENSE.txt"))
       and bool(LICENSE_RE.search("github.com/a/b/c/fonts/OFL-1.1.txt"))
       and not LICENSE_RE.search("github.com/a/b/c/SKILL.md"), "license classifier")

    # Hermetic zip fixture with two packages, one license, version front matter.
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp)
        buf = io.BytesIO()
        with zipfile.ZipFile(buf, "w") as zf:
            zf.writestr("github.com/acme/kit/alpha/SKILL.md",
                        "---\nname: alpha\nversion: 1.2.3\n---\nBODY SECRET\n")
            zf.writestr("github.com/acme/kit/alpha/LICENSE.txt", "LICENSE TEXT")
            zf.writestr("github.com/acme/kit/beta/SKILL.md", "---\nname: beta\n---\nBODY SECRET\n")
        fixture = out / "skills-data.zip"
        fixture.write_bytes(buf.getvalue())
        digest = hashlib.sha256(buf.getvalue()).hexdigest()
        derived = derive_archive(fixture, "skills-data.zip", digest, 3, "SKILL.md")
        ok(derived["packages"] == 2 and derived["license_entries"] == 1, "derived counts")
        ok(derived["packages_without_license"] == 1, "license gap counted")
        ok(derived["source_repos"] == {"github.com/acme/kit": 2}, "repo distribution")
        ok(derived["records"][0]["version"] == "1.2.3", "front matter version")
        ok(derived["records"][1].get("version") is None, "absent version stays null-free")
        ok("BODY SECRET" not in render(derived) and "LICENSE TEXT" not in render(derived),
           "no third-party body text leaked")
        ok(derived["records"][0]["primary_sha256"] ==
           hashlib.sha256(b"---\nname: alpha\nversion: 1.2.3\n---\nBODY SECRET\n").hexdigest(),
           "primary digest derived")
        for bad_sha, bad_count in (( "0" * 64, 3), (digest, 2)):
            try:
                derive_archive(fixture, "skills-data.zip", bad_sha, bad_count, "SKILL.md")
            except ValueError:
                checks += 1
            else:
                raise AssertionError("mutant: bad pin not rejected")
        # Unsafe zip entry is rejected.
        buf2 = io.BytesIO()
        with zipfile.ZipFile(buf2, "w") as zf:
            zf.writestr("../evil/SKILL.md", "x")
        evil = out / "evil.zip"
        evil.write_bytes(buf2.getvalue())
        try:
            derive_archive(evil, "skills-data.zip", sha256_file(evil), 1, "SKILL.md")
        except ValueError as exc:
            ok("unsafe zip entry" in str(exc), "mutant: unsafe entry caught")
        else:
            raise AssertionError("mutant: unsafe zip entry accepted")

    print(f"SELF-TEST PASS: derived seed inventory ({checks} cases)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    src = parser.add_mutually_exclusive_group()
    src.add_argument("--self-test", action="store_true")
    src.add_argument("--archive-dir", type=Path, help="directory containing both pinned zips")
    src.add_argument("--from-image", action="store_true",
                     help="extract pinned archives on demand from local podman image")
    parser.add_argument("--out", type=Path, default=DEFAULT_OUT)
    parser.add_argument("--check", action="store_true",
                        help="compare generated inventory to --out without writing")
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()
    if not (args.archive_dir or args.from_image):
        parser.error("one of --archive-dir or --from-image is required")

    pin = parse_pin(PIN_FILE.read_text(encoding="utf-8"))
    problems = validate_pin(pin)
    if problems:
        for p in problems:
            print(f"SEED PIN FAIL: {p}", file=sys.stderr)
        return 1

    temp_dir: tempfile.TemporaryDirectory[str] | None = None
    try:
        archive_dir = args.archive_dir
        if args.from_image or archive_dir is None:
            temp_dir = tempfile.TemporaryDirectory()
            archive_dir = Path(temp_dir.name)
            rc = extract("podman", pin, archive_dir, pin["fields"]["image_ref"])
            if rc != 0:
                return rc
        text = render(derive(pin, archive_dir))
        if args.check:
            current = args.out.read_text(encoding="utf-8") if args.out.exists() else ""
            if current != text:
                print(f"INVENTORY CHECK FAIL: {args.out} is stale or modified", file=sys.stderr)
                return 1
            print(f"INVENTORY CHECK OK: {args.out} matches pinned seed archives")
            return 0
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(text, encoding="utf-8")
        print(f"INVENTORY OK: {args.out} ({len(text)} bytes, metadata only)")
        return 0
    finally:
        if temp_dir is not None:
            temp_dir.cleanup()


if __name__ == "__main__":
    raise SystemExit(main())
