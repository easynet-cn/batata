#!/usr/bin/env python3
"""Compile and run one Rust SDK E2E suite against the given Nacos-compatible server.

Usage:
    run_suite.py [--timing] <suite_dir> <report_dir> <server_addr> [context_path]

The suite is compiled once with `cargo test --offline --no-run`; each resulting
test binary is then executed with BATATA_SDK_SERVER pointing at <server_addr>.
Standard libtest output is saved as <report_dir>/<suite>/<binary>.log for the
offline analyzer. With --timing, each case is additionally executed alone via
`--exact` and its wall-clock duration recorded in <report_dir>/<side>/timings.tsv.
This script always exits 0 (advisory harness).
"""
from __future__ import annotations

import json
import os
import subprocess
import sys
import time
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
            if exe and "latency_probe_test" not in exe:
                bins.append(Path(exe))
    if proc.returncode != 0:
        print(f"COMPILE_FAILED rc={proc.returncode}", file=sys.stderr)
        print(proc.stderr[-4000:], file=sys.stderr)
    return sorted(set(bins))


def list_cases(binary: Path, env: dict[str, str], cwd: Path) -> list[str]:
    try:
        proc = subprocess.run(
            [str(binary), "--list"],
            cwd=cwd,
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
            check=False,
        )
    except subprocess.TimeoutExpired:
        return []
    cases = []
    for line in proc.stdout.splitlines():
        if line.endswith(": test"):
            cases.append(line[: -len(": test")].strip())
    return cases


def measure_cases(
    binary: Path,
    suite_name: str,
    env: dict[str, str],
    cwd: Path,
    timing_file: Path,
) -> None:
    """Run each case alone so wall time is attributable to one operation."""
    for case in list_cases(binary, env, cwd):
        start = time.monotonic()
        try:
            proc = subprocess.run(
                [str(binary), "--exact", case, "--nocapture", "--test-threads=1"],
                cwd=cwd,
                env=env,
                capture_output=True,
                text=True,
                timeout=BINARY_TIMEOUT_SECONDS,
                check=False,
            )
            rc = proc.returncode
        except subprocess.TimeoutExpired:
            rc = 124
        elapsed_ms = int((time.monotonic() - start) * 1000)
        with timing_file.open("a") as f:
            f.write(f"{suite_name}\t{case}\t{elapsed_ms}\t{rc}\n")


def main(argv: list[str]) -> int:
    timing = False
    args = list(argv[1:])
    if args and args[0] == "--timing":
        timing = True
        args = args[1:]
    if len(args) < 3:
        print(__doc__, file=sys.stderr)
        return 2
    suite_dir = Path(args[0]).resolve()
    report_dir = Path(args[1]).resolve()
    server_addr = args[2]
    context_path = args[3] if len(args) > 3 else "/nacos"
    suite_name = suite_dir.name
    out_dir = report_dir / suite_name
    out_dir.mkdir(parents=True, exist_ok=True)

    bins = compile_bins(suite_dir)
    print(f"[{suite_name}] compiled {len(bins)} test binaries", flush=True)
    env = os.environ.copy()
    env["BATATA_SDK_SERVER"] = server_addr
    env["BATATA_SDK_CONTEXT_PATH"] = context_path
    timing_file = report_dir / "timings.tsv"
    if timing:
        timing_file.parent.mkdir(parents=True, exist_ok=True)
        if not timing_file.exists():
            timing_file.write_text("suite\tcase\tduration_ms\trc\n")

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
        if timing:
            measure_cases(binary, suite_name, env, suite_dir, timing_file)
        print(f"  {binary.stem}: rc={rc} -> {log.name}", flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
