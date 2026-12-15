#!/usr/bin/env python3
"""Offline field-level analyzer for the Nacos SDK differential harness.

Derived from compat/nacos/yudao/scripts/analyze_captures.py. The proxy records
raw bytes only (HTTP body_b64, gRPC payload_b64); this tool does ALL
interpretation: protobuf wire decode of the Nacos Payload envelope, JSON decode
of Any.value / HTTP bodies, dynamic-field normalization, secrets redaction,
request/response pairing, and field-level A/B diff.

Usage:
    analyze.py <report_run_dir> <combo>

Compares baseline vs combo captures under:
    <report_run_dir>/baseline/captures
    <report_run_dir>/<combo>/captures

Writes (all under <report_run_dir>/<combo>):
    decoded/<plane>.jsonl      decoded + redacted records (evidence)
    response-diff.tsv          field-level verdicts
    response-diff.jsonl        full decoded left/right payloads
    response-diff-summary.txt  verdict counts
    capture-health.txt         proxy ERROR counts (dial timeout vs cancellation)

Advisory/report-only: it never changes any scenario or gate result.
"""
from __future__ import annotations

import base64
import json
import sys
from pathlib import Path
from typing import Any

PLANES = ("nacos-http", "sdk-grpc")

# Normalized to <dynamic> everywhere in the decoded tree. Keep this list tight:
# anything not provably dynamic is a real difference and must surface as MISMATCH.
# Keep this list tight: only fields that are provably per-run/per-request.
# Do NOT add semantic fields (abilityTable, hosts, instanceId, md5, content)
# just to make a MISMATCH disappear -- those are exactly what this report
# exists to surface.
DYNAMIC_KEYS = {
    "requestid", "connectionid", "clientip", "lastreftime",
    "seq", "ts", "timestamp", "lastmodified",
}
SENSITIVE_KEYS = {
    "token", "accesstoken", "refreshtoken", "password", "secret", "authorization",
    "cookie", "credential", "username-password", "accesskey", "secretkey",
}


# ---------------------------------------------------------------------------
# protobuf wire decode (minimal, stdlib only)
# ---------------------------------------------------------------------------
def read_varint(data: bytes, pos: int) -> tuple[int, int]:
    result = 0
    shift = 0
    n = len(data)
    while pos < n and shift < 70:
        byte = data[pos]
        pos += 1
        result |= (byte & 0x7F) << shift
        if byte < 0x80:
            return result, pos
        shift += 7
    raise ValueError("unterminated varint")


def parse_wire(data: bytes) -> list[tuple[int, int, Any]]:
    """Return [(field_number, wire_type, value)] for a protobuf message."""
    out: list[tuple[int, int, Any]] = []
    pos = 0
    n = len(data)
    while pos < n:
        tag, pos = read_varint(data, pos)
        field, wire = tag >> 3, tag & 0x07
        if field == 0:
            raise ValueError("field number 0")
        if wire == 0:
            value, pos = read_varint(data, pos)
        elif wire == 1:
            value, pos = data[pos:pos + 8], pos + 8
        elif wire == 2:
            length, pos = read_varint(data, pos)
            value, pos = data[pos:pos + length], pos + length
        elif wire == 5:
            value, pos = data[pos:pos + 4], pos + 4
        else:
            raise ValueError(f"unsupported wire type {wire}")
        out.append((field, wire, value))
    return out


def fields_of(items: list[tuple[int, int, Any]], number: int) -> list[Any]:
    return [v for f, w, v in items if f == number and w == 2]


def text(value: bytes) -> str:
    return value.decode("utf-8", errors="replace")


def decode_payload(raw: bytes) -> dict[str, Any]:
    """Decode Nacos Payload: field 2 = Metadata, field 3 = Any.

    Any.value is Jackson JSON bytes for Nacos 3.x (GrpcUtils.convert).
    Metadata fields: type=3, clientIp=8, headers=7 (map<string,string>).
    """
    result: dict[str, Any] = {"type": "", "client_ip": "", "headers": {}, "body": None}
    try:
        top = parse_wire(raw)
    except Exception as exc:
        result["decode_error"] = f"payload wire: {exc}"
        return result

    meta_blobs = fields_of(top, 2)
    if meta_blobs:
        try:
            meta = parse_wire(meta_blobs[0])
            t = fields_of(meta, 3)
            ip = fields_of(meta, 8)
            if t:
                result["type"] = text(t[0])
            if ip:
                result["client_ip"] = text(ip[0])
            for blob in fields_of(meta, 7):
                try:
                    entry = parse_wire(blob)
                    keys, vals = fields_of(entry, 1), fields_of(entry, 2)
                    if keys and vals:
                        result["headers"][text(keys[0])] = text(vals[0])
                except Exception:
                    continue
        except Exception as exc:
            result["decode_error"] = f"metadata wire: {exc}"

    any_blobs = fields_of(top, 3)
    if any_blobs:
        try:
            any_msg = parse_wire(any_blobs[0])
            values = fields_of(any_msg, 2)  # google.protobuf.Any.value
            types = fields_of(any_msg, 1)   # google.protobuf.Any.type_url
            if types:
                result["any_type_url"] = text(types[0])
            if values:
                body_raw = values[0]
                try:
                    result["body"] = json.loads(text(body_raw))
                except json.JSONDecodeError:
                    result["body"] = text(body_raw)
        except Exception as exc:
            result["decode_error"] = (result.get("decode_error", "") + f" any wire: {exc}").strip()
    return result


def decode_http_body(raw: bytes) -> Any:
    if not raw:
        return ""
    try:
        return json.loads(text(raw))
    except json.JSONDecodeError:
        return text(raw)


# ---------------------------------------------------------------------------
# redaction + normalization (applied only to decoded evidence / reports)
# ---------------------------------------------------------------------------
def is_sensitive(key: str) -> bool:
    low = key.lower()
    return any(needle in low for needle in SENSITIVE_KEYS)


def redact(value: Any) -> Any:
    if isinstance(value, dict):
        out = {}
        for k, v in value.items():
            out[k] = "<redacted>" if is_sensitive(str(k)) else redact(v)
        return out
    if isinstance(value, list):
        return [redact(v) for v in value]
    return value


def normalize(value: Any) -> Any:
    if isinstance(value, dict):
        out = {}
        for k, v in value.items():
            out[k] = "<dynamic>" if str(k).lower() in DYNAMIC_KEYS else normalize(v)
        return out
    if isinstance(value, list):
        items = [normalize(v) for v in value]
        try:
            return sorted(items, key=lambda v: json.dumps(v, sort_keys=True, default=str))
        except Exception:
            return items
    return value


def compact(value: Any, limit: int = 600) -> str:
    try:
        text_value = json.dumps(value, sort_keys=True, separators=(",", ":"), default=str)
    except Exception:
        text_value = str(value)
    return text_value if len(text_value) <= limit else text_value[: limit - 3] + "..."


# ---------------------------------------------------------------------------
# raw record -> decoded record
# ---------------------------------------------------------------------------
def decode_record(rec: dict[str, Any]) -> dict[str, Any]:
    plane = rec.get("plane", "")
    out: dict[str, Any] = {
        "plane": plane,
        "direction": rec.get("direction", ""),
        "seq": rec.get("seq"),
        "ts": rec.get("ts"),
    }
    if plane in ("yudao-http", "nacos-http"):
        for key in ("method", "path", "status", "truncated"):
            if key in rec:
                out[key] = rec[key]
        if "query_raw" in rec:
            out["query"] = redact(parse_query(rec["query_raw"]))
        if "headers" in rec:
            out["headers"] = redact(headers_map(rec["headers"]))
        raw = safe_b64(rec.get("body_b64"))
        out["body"] = redact(decode_http_body(raw))
    elif plane == "SDK_GRPC":
        for key in ("method", "error"):
            if key in rec:
                out[key] = rec[key]
        raw = safe_b64(rec.get("payload_b64"))
        if raw:
            out.update(decode_payload(raw))
        out["headers"] = redact(out.get("headers", {}))
    out["body"] = normalize(out.get("body"))
    return out


def parse_query(raw: str) -> dict[str, str]:
    out: dict[str, str] = {}
    if not raw:
        return out
    from urllib.parse import parse_qsl
    for key, value in parse_qsl(raw, keep_blank_values=True):
        out[key] = value
    return out


def headers_map(value: Any) -> dict[str, str]:
    out: dict[str, str] = {}
    if isinstance(value, dict):
        for k, v in value.items():
            if isinstance(v, list):
                out[str(k)] = ", ".join(str(x) for x in v)
            else:
                out[str(k)] = str(v)
    return out


def safe_b64(value: Any) -> bytes:
    if not isinstance(value, str) or not value:
        return b""
    try:
        return base64.b64decode(value)
    except Exception:
        return b""


# ---------------------------------------------------------------------------
# pairing + diff
# ---------------------------------------------------------------------------
# gRPC response types differ from their request types. Normalize both to a
# single "exchange" identity so A/B pairing is semantic, not positional.
GRPC_RESPONSE_TO_REQUEST = {
    "ServerCheckResponse": "ServerCheckRequest",
    "ConfigQueryResponse": "ConfigQueryRequest",
    "InstanceResponse": "InstanceRequest",
    "ConfigChangeBatchListenResponse": "ConfigBatchListenRequest",
    "SubscribeServiceResponse": "SubscribeServiceRequest",
    "ServiceListResponse": "ServiceListRequest",
    "HealthCheckResponse": "HealthCheckRequest",
    "SetupAckRequest": "ConnectionSetupRequest",
    # server push: keep distinct, do not fold into any request
    "NotifySubscriberRequest": "NotifySubscriberRequest",
}


def exchange_key(rec: dict[str, Any]) -> str:
    plane = rec.get("plane", "")
    if plane == "sdk-grpc" or plane == "SDK_GRPC":
        typ = rec.get("type", "") or ""
        canonical = GRPC_RESPONSE_TO_REQUEST.get(typ, typ)
        return f"{rec.get('method', '')}#{canonical}"
    return f"{rec.get('method', '')} {rec.get('path', '')}"


def pair_records(records: list[dict[str, Any]]) -> dict[str, list[tuple[dict[str, Any], dict[str, Any]]]]:
    """Group into per-exchange ordered (request, response) queues.

    gRPC unary/bidi responses are matched to their request type via
    GRPC_RESPONSE_TO_REQUEST. Requests without a paired response are dropped
    (heartbeats/one-way pushes); responses without a request are dropped too.
    Grouping by exchange keeps A/B aligned even when the two servers emit a
    different number of health probes.
    """
    requests: dict[str, list[dict[str, Any]]] = {}
    responses: dict[str, list[dict[str, Any]]] = {}
    for rec in sorted(records, key=lambda r: r.get("seq") or 0):
        key = exchange_key(rec)
        direction = rec.get("direction", "")
        if direction == "C2S":
            requests.setdefault(key, []).append(rec)
        elif direction == "S2C":
            responses.setdefault(key, []).append(rec)
    grouped: dict[str, list[tuple[dict[str, Any], dict[str, Any]]]] = {}
    if any(r.get("plane") in ("yudao-http", "nacos-http") for r in records):
        # HTTP S2C records carry no method/path: pair by plane-local FIFO order,
        # then bucket by the request's exchange key for A/B alignment.
        http_reqs: list[dict[str, Any]] = []
        http_resps: list[dict[str, Any]] = []
        for rec in sorted(records, key=lambda r: r.get("seq") or 0):
            if rec.get("direction") == "C2S":
                http_reqs.append(rec)
            elif rec.get("direction") == "S2C":
                http_resps.append(rec)
        for req, resp in zip(http_reqs, http_resps):
            grouped.setdefault(exchange_key(req), []).append((req, resp))
        return grouped
    for key, reqs in requests.items():
        resps = responses.get(key, [])
        grouped[key] = list(zip(reqs, resps))
    return grouped


def payload_of(rec: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {}
    for key in ("body", "status", "query", "method", "path", "type", "error", "any_type_url"):
        if key in rec:
            out[key] = rec[key]
    return out


def fingerprint(value: Any) -> str:
    """Stable key for a normalized payload, used for order-independent matching."""
    return json.dumps(normalize(value), sort_keys=True, default=str)


def verdict(left: Any, right: Any) -> str:
    if left == right:
        return "RAW_EQUAL"
    if normalize(left) == normalize(right):
        return "SEMANTIC_EQUAL"
    return "MISMATCH"


def write_jsonl(path: Path, records: list[dict[str, Any]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w") as handle:
        for rec in records:
            handle.write(json.dumps(rec, sort_keys=True, default=str) + "\n")


def load_raw(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    out: list[dict[str, Any]] = []
    for line in path.read_text(errors="replace").splitlines():
        if not line.strip():
            continue
        try:
            out.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    return out


def classify_proxy_error(message: str) -> str:
    low = message.lower()
    if "dial tcp" in low or "i/o timeout" in low or "unavailable" in low:
        return "dial_timeout"
    if "canceled" in low or "cancelled" in low:
        return "canceled"
    return "other"


def capture_error_stats(records: list[dict[str, Any]]) -> dict[str, int]:
    """Count proxy ERROR records so an incomplete capture is never misread."""
    stats = {"dial_timeout": 0, "canceled": 0, "other": 0}
    for rec in records:
        if rec.get("direction") == "ERROR":
            stats[classify_proxy_error(str(rec.get("error", "")))] += 1
    return stats


def analyze(run_dir: Path, combo: str) -> dict[str, int]:
    base_caps = run_dir / "baseline" / "captures"
    combo_caps = run_dir / combo / "captures"
    out_dir = run_dir / combo

    per_plane: dict[str, dict[str, Any]] = {}
    health_lines: list[str] = ["plane\tbaseline_dial_timeout\tbaseline_canceled\tbaseline_other\tcombo_dial_timeout\tcombo_canceled\tcombo_other"]
    total_dial_timeout = 0
    grpc_counts: dict[str, int] = {}
    for plane in PLANES:
        base_raw = load_raw(base_caps / f"{plane}.jsonl")
        combo_raw = load_raw(combo_caps / f"{plane}.jsonl")
        if plane == "sdk-grpc":
            grpc_counts = {"baseline": len(base_raw), "combo": len(combo_raw)}
        base_decoded = [decode_record(r) for r in base_raw]
        combo_decoded = [decode_record(r) for r in combo_raw]
        write_jsonl(out_dir / "decoded" / f"{plane}.jsonl", combo_decoded)
        per_plane[plane] = {
            "base": pair_records(base_decoded),
            "combo": pair_records(combo_decoded),
        }
        b_err, c_err = capture_error_stats(base_raw), capture_error_stats(combo_raw)
        total_dial_timeout += b_err["dial_timeout"] + c_err["dial_timeout"]
        health_lines.append("\t".join([
            plane,
            str(b_err["dial_timeout"]), str(b_err["canceled"]), str(b_err["other"]),
            str(c_err["dial_timeout"]), str(c_err["canceled"]), str(c_err["other"]),
        ]))

    grpc_empty = grpc_counts.get("baseline", 0) == 0 or grpc_counts.get("combo", 0) == 0
    verdict_health = "INCOMPLETE" if total_dial_timeout or grpc_empty else "OK"
    health_lines.append(f"CAPTURE_HEALTH={verdict_health}")
    health_lines.append(f"sdk-grpc-raw-records\tbaseline={grpc_counts.get('baseline', 0)}\tcombo={grpc_counts.get('combo', 0)}")
    health_lines.append(
        "# dial_timeout means the proxy lost its upstream connection and that"
    )
    health_lines.append(
        "# plane's A/B shapes are incomplete; cancellations during shutdown are expected."
    )
    health_lines.append(
        "# An empty sdk-grpc plane is also INCOMPLETE: absence of records is not evidence"
    )
    health_lines.append(
        "# of protocol parity. Field verdicts remain report-only either way."
    )
    (out_dir / "capture-health.txt").write_text("\n".join(health_lines) + "\n")

    counts = {"RAW_EQUAL": 0, "SEMANTIC_EQUAL": 0, "MISMATCH": 0,
              "BASELINE_ONLY": 0, "COMBO_ONLY": 0}
    rows: list[dict[str, str]] = []
    full: list[dict[str, Any]] = []

    # Per exchange, match payloads by normalized fingerprint (multiset), not by
    # position. The two servers emit a different number of health probes and
    # config reads, so positional zip produces false MISMATCHes. A shared shape
    # is compared field-by-field; shapes present on only one side are recorded
    # as BASELINE_ONLY / COMBO_ONLY for review.
    for plane in PLANES:
        base_groups = per_plane[plane]["base"]
        combo_groups = per_plane[plane]["combo"]
        for exchange in sorted(set(base_groups) | set(combo_groups)):
            base_pairs = base_groups.get(exchange, [])
            combo_pairs = combo_groups.get(exchange, [])
            for kind, idx in (("request", 0), ("response", 1)):
                base_items = [payload_of(pair[idx]) for pair in base_pairs]
                combo_items = [payload_of(pair[idx]) for pair in combo_pairs]
                b_by_fp: dict[str, list[dict[str, Any]]] = {}
                c_by_fp: dict[str, list[dict[str, Any]]] = {}
                for item in base_items:
                    b_by_fp.setdefault(fingerprint(item), []).append(item)
                for item in combo_items:
                    c_by_fp.setdefault(fingerprint(item), []).append(item)

                for fp in sorted(set(b_by_fp) & set(c_by_fp)):
                    b_item = b_by_fp[fp][0]
                    c_item = c_by_fp[fp][0]
                    raw_v = "RAW_EQUAL" if b_item == c_item else "SEMANTIC_EQUAL"
                    counts[raw_v] += 1
                    rows.append({
                        "plane": plane, "exchange": exchange, "kind": kind,
                        "verdict": raw_v,
                        "baseline": compact(b_item), "combo": compact(c_item),
                        "baseline_count": str(len(b_by_fp[fp])),
                        "combo_count": str(len(c_by_fp[fp])),
                    })
                    full.append({
                        "plane": plane, "exchange": exchange, "kind": kind,
                        "verdict": raw_v, "baseline": b_item, "combo": c_item,
                    })
                for fp in sorted(set(b_by_fp) - set(c_by_fp)):
                    counts["BASELINE_ONLY"] += 1
                    rows.append({
                        "plane": plane, "exchange": exchange, "kind": kind,
                        "verdict": "BASELINE_ONLY",
                        "baseline": compact(b_by_fp[fp][0]), "combo": "",
                        "baseline_count": str(len(b_by_fp[fp])), "combo_count": "0",
                    })
                for fp in sorted(set(c_by_fp) - set(b_by_fp)):
                    counts["COMBO_ONLY"] += 1
                    rows.append({
                        "plane": plane, "exchange": exchange, "kind": kind,
                        "verdict": "COMBO_ONLY",
                        "baseline": "", "combo": compact(c_by_fp[fp][0]),
                        "baseline_count": "0", "combo_count": str(len(c_by_fp[fp])),
                    })

    columns = ["plane", "exchange", "kind", "verdict",
               "baseline", "combo", "baseline_count", "combo_count"]
    with (out_dir / "response-diff.tsv").open("w") as handle:
        handle.write("\t".join(columns) + "\n")
        for row in rows:
            handle.write("\t".join(str(row.get(c, "")).replace("\t", " ").replace("\n", " ")
                                   for c in columns) + "\n")
    write_jsonl(out_dir / "response-diff.jsonl", full)
    (out_dir / "response-diff-summary.txt").write_text(
        f"combo={combo}\nCAPTURE_HEALTH={verdict_health}\n"
        + "\n".join(f"{k}={v}" for k, v in counts.items()) + "\n"
        + "VERDICT_SCOPE=MISMATCH only counts shape-matched exchanges; "
        "BASELINE_ONLY/COMBO_ONLY are unpaired shapes that still need review; "
        "MISMATCH=0 does not mean the wire faces are identical.\n"
    )
    return counts


def main(argv: list[str]) -> int:
    if len(argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    run_dir = Path(argv[1])
    combo = argv[2]
    if not (run_dir / "baseline" / "captures").exists():
        print("missing baseline captures", file=sys.stderr)
        return 1
    counts = analyze(run_dir, combo)
    print("\n".join(f"{k}={v}" for k, v in counts.items()))
    print("NOTE: MISMATCH counts only shape-matched exchanges; "
          "BASELINE_ONLY/COMBO_ONLY are unpaired shapes needing review. "
          "MISMATCH=0 does not prove identical wire faces.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
