#!/usr/bin/env python3
"""Run symmetric Rust vs Java SDK latency probes against one server.

Usage:
    run_client_probes.py --addr 127.0.0.1:19148 --side baseline --out <report>/<side>

Both probes construct a fresh client per operation and execute the same eight
logical operations, so cold-start costs are comparable. Advisory only.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[4]
ASSETS = REPO / "compat/nacos/rust-sdk-ab"
RUST_SUITE = REPO / "sdk-tests/batata-client-tests"
JAVA_SUITE = REPO / "sdk-tests/nacos-java-tests"


def rust_probe_bin() -> Path | None:
    proc = subprocess.run(
        ["cargo", "test", "--offline", "--no-run", "--message-format=json"],
        cwd=RUST_SUITE,
        capture_output=True,
        text=True,
        check=False,
    )
    for line in proc.stdout.splitlines():
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        exe = msg.get("executable")
        if msg.get("reason") == "compiler-artifact" and exe and "latency_probe_test" in exe:
            return Path(exe)
    return None


def run_rust(addr: str, out: Path) -> None:
    binary = rust_probe_bin()
    if binary is None:
        (out / "rust-probe.tsv").write_text("client\tstep\tstatus\telapsed_ms\n")
        print("[rust-probe] binary not found", file=sys.stderr)
        return
    env = os.environ.copy()
    env["BATATA_SDK_SERVER"] = addr
    env["BATATA_SDK_USERNAME"] = "nacos"
    env["BATATA_SDK_PASSWORD"] = "nacos"
    env["BATATA_LATENCY_PROBE_OUT"] = str(out / "rust-probe.tsv")
    proc = subprocess.run(
        [str(binary), "latency_probe", "--exact", "--nocapture"],
        cwd=RUST_SUITE,
        env=env,
        capture_output=True,
        text=True,
        timeout=300,
        check=False,
    )
    print(f"[rust-probe] rc={proc.returncode}", flush=True)
    if proc.returncode != 0:
        print(proc.stdout[-2000:] + proc.stderr[-2000:], file=sys.stderr)


def java_classpath() -> str:
    cp_file = Path("/tmp/rust-sdk-ab-java-cp.txt")
    if not cp_file.is_file():
        subprocess.run(
            ["mvn", "-q", "-o", "dependency:build-classpath", f"-Dmdep.outputFile={cp_file}"],
            cwd=JAVA_SUITE,
            capture_output=True,
            text=True,
            check=True,
        )
    return cp_file.read_text().strip()


def run_java(addr: str, out: Path) -> None:
    cp = java_classpath()
    classes = Path("/tmp/rust-sdk-ab-java-classes")
    classes.mkdir(parents=True, exist_ok=True)
    source = ASSETS / "java/ClientLatencyProbe.java"
    subprocess.run(
        ["javac", "-cp", cp, "-d", str(classes), str(source)],
        capture_output=True,
        text=True,
        check=True,
    )
    proc = subprocess.run(
        [
            "java", "-cp", f"{classes}:{cp}", "ClientLatencyProbe",
            addr, "nacos", "nacos", str(out / "java-probe.tsv"),
        ],
        capture_output=True,
        text=True,
        timeout=300,
        check=False,
    )
    print(f"[java-probe] rc={proc.returncode}", flush=True)
    if proc.returncode != 0:
        print(proc.stdout[-2000:] + proc.stderr[-2000:], file=sys.stderr)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--addr", required=True)
    parser.add_argument("--side", required=True)
    parser.add_argument("--out", required=True)
    args = parser.parse_args()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    run_rust(args.addr, out)
    run_java(args.addr, out)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
