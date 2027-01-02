#!/usr/bin/env python3
"""Unified offline analyzer for yudao compatibility proxy captures.

The proxy records raw bytes only (HTTP body_b64, gRPC payload_b64). All
interpretation -- protobuf wire decode, HTTP body decode, secrets redaction,
dynamic-field normalization, pairing, and field-level A/B diff -- is delegated
to compat/_shared/capture_diff.py so every harness shares one implementation.

Usage:
    analyze_captures.py <report_run_dir> <combo> [baseline_combo]

Compares baseline vs combo captures under:
    <report_run_dir>/baseline/captures
    <report_run_dir>/<combo>/captures

Writes (all under <report_run_dir>/<combo>):
    decoded/<plane>.jsonl      decoded + redacted records (evidence)
    response-diff.tsv          field-level verdicts
    response-diff.jsonl        full decoded left/right payloads
    response-diff-summary.txt  verdict counts (incl. value-level MISMATCH)
    capture-health.txt         proxy ERROR counts (dial timeout vs cancellation)

Report-only: it never changes COMBO_RESULT.
"""
from __future__ import annotations

import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "_shared"))
import capture_diff as cd

PLANES = cd.YUDAO_CONFIG.planes
DYNAMIC_KEYS = cd.YUDAO_DYNAMIC_KEYS
SENSITIVE_KEYS = cd.SENSITIVE_KEYS
GRPC_RESPONSE_TO_REQUEST = cd.YUDAO_GRPC_RESPONSE_TO_REQUEST

# Re-export the shared helpers so any external caller keeps working.
decode_record = cd.decode_record
decode_payload = cd.decode_payload
decode_http_body = cd.decode_http_body
normalize = cd.normalize
fingerprint = cd.fingerprint
field_shape = cd.field_shape
pair_records = cd.pair_records_yudao
payload_of = cd.payload_of
verdict = cd.verdict
compact = cd.compact
write_jsonl = cd.write_jsonl
load_raw = cd.load_raw
classify_proxy_error = cd.classify_proxy_error
capture_error_stats = cd.capture_error_stats


def analyze(run_dir: Path, combo: str, baseline_combo: str = "baseline") -> dict[str, int]:
    return cd.analyze(run_dir, combo, cd.YUDAO_CONFIG, baseline_combo)


def main(argv: list[str]) -> int:
    if len(argv) not in (3, 4):
        print(__doc__, file=sys.stderr)
        return 2
    run_dir = Path(argv[1])
    combo = argv[2]
    baseline_combo = argv[3] if len(argv) == 4 else "baseline"
    if not (run_dir / baseline_combo / "captures").exists():
        print(f"missing baseline captures for {baseline_combo}", file=sys.stderr)
        return 1
    counts = analyze(run_dir, combo, baseline_combo)
    print("\n".join(f"{k}={v}" for k, v in counts.items()))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
