#!/usr/bin/env python3
"""Compile and run one Rust SDK E2E suite against the given Nacos-compatible server.

Usage:
    run_suite.py <suite_dir> <report_dir> <server_addr> [context_path]

The suite is compiled once with `cargo test --offline --no-run`; each resulting
test binary is then executed with BATATA_SDK_SERVER pointing at <server_addr>.
Standard libtest output is saved as <report_dir>/<suite>/<binary>.log for the
offline analyzer. This script always exits 0 (advisory harness).
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path

BINARY_TIMEOUT_SECONDS = 300


def compile_bins(suite_dir: Path) -> list[Path]:
    proc = subprocess.run(
        ["cargo", "test", "--offline", "--no-run", "--message-format=json"],
        cwd=suite_dir,
        capture_output=True,
        text=True,
        check=False,
    )
    bins: list[Path] = []
    for line in proc.stdout.splitlines():
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if msg.get("reason") == "compiler-artifact" and msg.get("profile", {}).get("test"):
            exe = msg.get("executable")
            if exe:
                bins.append(Path(exe))
    if proc.returncode != 0:
        print(f"COMPILE_FAILED rc={proc.returncode}", file=sys.stderr)
        print(proc.stderr[-4000:], file=sys.stderr)
    return sorted(set(bins))


def main(argv: list[str]) -> int:
    if len(argv) < 4:
        print(__doc__, file=sys.stderr)
        return 2
    suite_dir = Path(argv[1]).resolve()
    report_dir = Path(argv[2]).resolve()
    server_addr = argv[3]
    context_path = argv[4] if len(argv) > 4 else "/nacos"
    suite_name = suite_dir.name
    out_dir = report_dir / suite_name
    out_dir.mkdir(parents=True, exist_ok=True)

    bins = compile_bins(suite_dir)
    print(f"[{suite_name}] compiled {len(bins)} test binaries", flush=True)
    env = os.environ.copy()
    env["BATATA_SDK_SERVER"] = server_addr
    env["BATATA_SDK_CONTEXT_PATH"] = context_path

    for binary in bins:
        log = out_dir / f"{binary.stem}.log"
        cmd = [str(binary), "--test-threads=4", "--nocapture"]
        try:
            proc = subprocess.run(
                cmd,
                cwd=suite_dir,
                env=env,
                capture_output=True,
                text=True,
                timeout=BINARY_TIMEOUT_SECONDS,
                check=False,
            )
            log.write_text(proc.stdout + "\n--- stderr ---\n" + proc.stderr)
            rc = proc.returncode
        except subprocess.TimeoutExpired as exc:
            out = (exc.stdout or b"").decode(errors="replace") if isinstance(exc.stdout, bytes) else (exc.stdout or "")
            err = (exc.stderr or b"").decode(errors="replace") if isinstance(exc.stderr, bytes) else (exc.stderr or "")
            log.write_text(out + "\n--- stderr ---\n" + err + f"\nTIMEOUT after {BINARY_TIMEOUT_SECONDS}s\n")
            rc = 124
        print(f"  {binary.stem}: rc={rc} -> {log.name}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
