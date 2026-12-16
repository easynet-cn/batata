#!/usr/bin/env python3
"""Wire-level analysis for sdk-ab: per-language A/B + cross-language shape diff.

Per-language A/B reuses sdk-diff's analyze.py verbatim (imported, not copied):
    <run>/<lang>/baseline/captures -> <run>/<lang>/batata/captures

Cross-language compares the FIELD SET of each exchange between Java and Go
SDK captures, for a given side (baseline or batata). Java serialisation is
more permissive than Go; this surfaces cases where batata's wire shape works
for one SDK but not the other.

Writes under <run>/<lang>/:
    (analyze.py outputs: response-diff.tsv, capture-health.txt, ...)
and under <run>/:
    cross-lang.tsv             exchange | side | java_fields | go_fields | only_java | only_go
    cross-lang-summary.txt     counts + captured health

Advisory/report-only: exit code always 0.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parents[4]
sys.path.insert(0, str(REPO / "compat" / "nacos" / "sdk-diff" / "scripts"))
import analyze as az  # noqa: E402  (reuse sdk-diff decoder/analyzer verbatim)


def load_decoded(cap_dir: Path) -> list[dict[str, Any]]:
    records: list[dict[str, Any]] = []
    for plane in az.PLANES:
        for rec in az.load_raw(cap_dir / f"{plane}.jsonl"):
            records.append(az.decode_record(rec))
    return records


def field_set(payload: Any, prefix: str = "") -> set[str]:
    out: set[str] = set()
    if isinstance(payload, dict):
        for k, v in payload.items():
            key = f"{prefix}.{k}" if prefix else str(k)
            out.add(key)
            out |= field_set(v, key)
    elif isinstance(payload, list):
        for v in payload[:3]:
            out |= field_set(v, prefix + "[]")
    return out


def shape_by_exchange(decoded: list[dict[str, Any]]) -> dict[str, set[str]]:
    """Union of field paths for both sides, keyed by request-defined exchange.

    Pairing is delegated to analyze.pair_records, which partitions planes
    before pairing; this avoids the old cross-plane FIFO contamination.
    """
    grouped = az.pair_records(decoded)
    shapes: dict[str, set[str]] = {}
    for exchange, pairs in grouped.items():
        fields: set[str] = set()
        for pair in pairs:
            for member in pair:
                fields |= field_set(az.payload_of(member))
        if fields:
            shapes[exchange] = fields
    return shapes


def cross_language(run_dir: Path) -> dict[str, int]:
    java_base = shape_by_exchange(load_decoded(run_dir / "java" / "baseline" / "captures"))
    go_base = shape_by_exchange(load_decoded(run_dir / "go" / "baseline" / "captures"))
    java_bat = shape_by_exchange(load_decoded(run_dir / "java" / "batata" / "captures"))
    go_bat = shape_by_exchange(load_decoded(run_dir / "go" / "batata" / "captures"))

    rows = ["exchange\tside\tjava_fields\tgo_fields\tonly_java\tonly_go"]
    counts = {"SAME_SHAPE": 0, "FIELD_DIFF": 0, "JAVA_ONLY_EXCHANGE": 0, "GO_ONLY_EXCHANGE": 0}
    for side, jsh, gsh in (("baseline", java_base, go_base), ("batata", java_bat, go_bat)):
        for exchange in sorted(set(jsh) | set(gsh)):
            if exchange not in gsh:
                counts["JAVA_ONLY_EXCHANGE"] += 1
                continue
            if exchange not in jsh:
                counts["GO_ONLY_EXCHANGE"] += 1
                continue
            only_j = sorted(jsh[exchange] - gsh[exchange])
            only_g = sorted(gsh[exchange] - jsh[exchange])
            verdict = "FIELD_DIFF" if (only_j or only_g) else "SAME_SHAPE"
            counts[verdict] += 1
            rows.append("\t".join([
                exchange, side, str(len(jsh[exchange])), str(len(gsh[exchange])),
                ",".join(only_j), ",".join(only_g),
            ]))
    (run_dir / "cross-lang.tsv").write_text("\n".join(rows) + "\n")
    (run_dir / "cross-lang-summary.txt").write_text(
        "\n".join(f"{k}={v}" for k, v in counts.items()) + "\n"
        + "NOTE: cross-language FIELD_DIFF compares field NAMES only and is "
        "expected for SDK serialization differences; compare baseline vs batata "
        "deltas to see whether batata widens the gap. Not a pass/fail gate.\n"
    )
    return counts


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    run_dir = Path(argv[1])
    # Per-language A/B via the reused analyzer.
    for lang in ("java", "go"):
        caps = run_dir / lang / "baseline" / "captures"
        if caps.exists():
            print(f"[{lang} A/B] " + " ".join(
                f"{k}={v}" for k, v in az.analyze(run_dir / lang, "batata").items()
            ))
        else:
            print(f"warn: missing {lang}/baseline/captures", file=sys.stderr)
    print("[cross-lang] " + " ".join(f"{k}={v}" for k, v in cross_language(run_dir).items()))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
