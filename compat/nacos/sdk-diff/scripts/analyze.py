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
import gzip
import json
import re
import sys
from collections import Counter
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
    "seq", "ts", "timestamp", "lastmodified", "modifytime",
    # Upstream ConfigBasicInfo.id Javadoc: "Different storage datasource will
    # have different id" and "no actual meanings for usage"; it is an opaque
    # auto-generated row id, not a protocol-semantic value.
    "id",
}

# Values whose *prefix* is semantic but whose generated suffix is per-run.
# Do not add semantic content fields such as md5/content/abilityTable here.
DYNAMIC_VALUE_KEYS = {
    "dataid", "servicename", "namespace", "namespaceid", "tenant",
    "group", "groupname",
}
SENSITIVE_KEYS = {
    "token", "accesstoken", "refreshtoken", "password", "secret", "authorization",
    "cookie", "credential", "username-password", "accesskey", "secretkey",
}

# These are test-generated identifiers/name suffixes, not protocol semantics.
# Keeping them as literal values would make every run look like a wire change.
_DYNAMIC_UUID = re.compile(
    r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
)
_DYNAMIC_HEX_SUFFIX = re.compile(r"(?<=[A-Za-z0-9])-[0-9a-fA-F]{6,8}(?![0-9a-fA-F])")
_DYNAMIC_LONG_DECIMAL = re.compile(r"(?<![\w.])\d{12,19}(?![\w.])")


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
    # Nacos/Batata may gzip a JSON response. Capture stays raw; interpretation
    # happens here so gzip is not mistaken for a wire-shape difference.
    if raw[:2] == b"\x1f\x8b":
        try:
            raw = gzip.decompress(raw)
        except OSError:
            pass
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


def normalize_string(value: str) -> str:
    value = _DYNAMIC_UUID.sub("<uuid>", value)
    value = _DYNAMIC_HEX_SUFFIX.sub("-<rand>", value)
    value = _DYNAMIC_LONG_DECIMAL.sub("<ts>", value)
    # Test-generated names often append a single sequence number after the
    # random/timestamp stem: ngo-basic-<ts>-13 vs ngo-basic-<ts>-15.
    # Only strip it when the stem was already proven dynamic.
    if any(marker in value for marker in ("<uuid>", "<rand>", "<ts>")):
        value = re.sub(r"-\d{1,3}$", "-<n>", value)
    return value


_DYNAMIC_FORM_VALUE = re.compile(
    r"(?i)([?&]?\b(dataId|serviceName|namespaceId|namespace|groupName|group)=)([^&\r\n]+)"
)


def normalize_form_body(value: str) -> str:
    def replace(match: re.Match[str]) -> str:
        return match.group(1) + normalize_string(match.group(3))

    return _DYNAMIC_FORM_VALUE.sub(replace, value)


def normalize(value: Any, key: str = "") -> Any:
    if isinstance(value, dict):
        out = {}
        for k, v in value.items():
            name = str(k)
            out[name] = "<dynamic>" if name.lower() in DYNAMIC_KEYS else normalize(v, name)
        return out
    if isinstance(value, list):
        items = [normalize(v, key) for v in value]
        try:
            return sorted(items, key=lambda v: json.dumps(v, sort_keys=True, default=str))
        except Exception:
            return items
    if isinstance(value, str) and key.lower() in DYNAMIC_VALUE_KEYS:
        return normalize_string(value)
    if isinstance(value, str) and key.lower() == "body" and "=" in value:
        return normalize_form_body(value)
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
    for key in ("ts_ns", "elapsed_ns", "stream_id", "phase"):
        if key in rec:
            out[key] = rec[key]
    if plane in ("yudao-http", "nacos-http"):
        for key in ("method", "path", "status", "truncated"):
            if key in rec:
                out[key] = rec[key]
        if "query_raw" in rec:
            out["query"] = redact(parse_query(rec["query_raw"]))
        raw_headers = headers_map(rec.get("headers", {}))
        out["headers"] = redact(raw_headers)
        raw = safe_b64(rec.get("body_b64"))
        out["body"] = redact(decode_http_body(raw))
        for name in ("Nacos-Request-Id", "Request-Id", "RequestId", "X-Request-Id"):
            found = next((v for k, v in raw_headers.items() if k.lower() == name.lower()), "")
            if found:
                out["corr_id"] = found
                break
    elif plane == "SDK_GRPC":
        for key in ("method", "error"):
            if key in rec:
                out[key] = rec[key]
        raw = safe_b64(rec.get("payload_b64"))
        if raw:
            out.update(decode_payload(raw))
        out["headers"] = redact(out.get("headers", {}))
    body = out.get("body")
    if isinstance(body, dict):
        for name in ("requestId", "request_id"):
            if body.get(name):
                out["corr_id"] = str(body[name])
                break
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
# gRPC response types differ from their request types. Mapping is used only
# for response-to-request compatibility; the exchange identity itself is
# defined by the C2S request, never by the response. This matters because an
# auth failure may legitimately return ErrorResponse for ConfigQueryRequest.
GRPC_RESPONSE_TO_REQUEST = {
    "ServerCheckResponse": "ServerCheckRequest",
    "ConfigQueryResponse": "ConfigQueryRequest",
    "InstanceResponse": "InstanceRequest",
    "ConfigChangeBatchListenResponse": "ConfigBatchListenRequest",
    "SubscribeServiceResponse": "SubscribeServiceRequest",
    "ServiceListResponse": "ServiceListRequest",
    "QueryServiceResponse": "ServiceQueryRequest",
    "HealthCheckResponse": "HealthCheckRequest",
    "ConfigPublishResponse": "ConfigPublishRequest",
    "ConfigRemoveResponse": "ConfigRemoveRequest",
    "BatchInstanceResponse": "BatchInstanceRequest",
    "ConfigFuzzyWatchResponse": "ConfigFuzzyWatchRequest",
    "NamingFuzzyWatchResponse": "NamingFuzzyWatchRequest",
    "LockOperationResponse": "LockOperationRequest",
    "SetupAckRequest": "ConnectionSetupRequest",
}

# Server pushes are S2C requests; their client acks are C2S responses.
SERVER_PUSH_TYPES = {
    "NotifySubscriberRequest",
    "ConfigChangeNotifyRequest",
    "ConfigFuzzyWatchChangeNotifyRequest",
    "NamingFuzzyWatchSyncRequest",
    "ServerReloadRequest",
    "ConnectResetRequest",
}
CLIENT_ACK_TO_PUSH = {
    "NotifySubscriberResponse": "NotifySubscriberRequest",
    "ConfigChangeNotifyResponse": "ConfigChangeNotifyRequest",
    "ConfigFuzzyWatchChangeNotifyResponse": "ConfigFuzzyWatchChangeNotifyRequest",
    "NamingFuzzyWatchChangeNotifyResponse": "NamingFuzzyWatchSyncRequest",
}
CLIENT_ACK_TYPES = set(CLIENT_ACK_TO_PUSH)


def request_type(rec: dict[str, Any]) -> str:
    typ = rec.get("type", "") or ""
    if typ in CLIENT_ACK_TO_PUSH:
        return CLIENT_ACK_TO_PUSH[typ]
    return typ


def expected_request_type(response: dict[str, Any]) -> str:
    typ = response.get("type", "") or ""
    if typ in SERVER_PUSH_TYPES:
        return typ
    return GRPC_RESPONSE_TO_REQUEST.get(typ, typ)


def response_branch(rec: dict[str, Any] | None) -> str:
    if not rec:
        return "UNMATCHED"
    parts: list[str] = []
    typ = rec.get("type")
    if typ:
        parts.append(f"type={typ}")
    if rec.get("status") is not None:
        parts.append(f"status={rec['status']}")
    body = rec.get("body")
    if isinstance(body, dict):
        for key in ("resultCode", "errorCode", "success"):
            if key in body:
                parts.append(f"{key}={body[key]}")
    return "|".join(parts) if parts else "NONE"


def semantic_subtype(rec: dict[str, Any]) -> str:
    """Stable subtype from semantic enum/boolean fields, not generated IDs."""
    body = rec.get("body")
    if isinstance(body, dict):
        for key in ("type", "subscribe", "watchType", "operation", "action"):
            if key in body:
                return f"{key}={body[key]}"
    query = rec.get("query")
    if isinstance(query, dict) and query:
        return "q=" + ",".join(sorted(str(k) for k in query))
    return ""


def exchange_identity(req: dict[str, Any] | None, resp: dict[str, Any] | None) -> str:
    source = req if req else resp
    source = source or {}
    plane = source.get("plane", "")
    method = source.get("method", "") or ""
    if plane in ("sdk-grpc", "SDK_GRPC"):
        typ = request_type(source)
        sub = semantic_subtype(req or source)
        branch = response_branch(resp)
        return f"{method}#{typ}|sub={sub}|branch={branch}"
    path = source.get("path", "") or ""
    sub = semantic_subtype(req or source)
    branch = response_branch(resp)
    return f"{method} {path}|sub={sub}|branch={branch}"


def pair_records(records: list[dict[str, Any]]) -> dict[str, list[tuple[dict[str, Any], dict[str, Any]]]]:
    """Pair per plane and per stream using chronological compatible matching.

    - exchange identity is taken from the C2S request;
    - a response branch (typed / ErrorResponse / status) is part of the key;
    - server pushes are separate exchanges, paired with their client acks;
    - unmatched records are kept with a synthetic empty counterpart so
      cardinality differences remain visible.
    """
    grouped: dict[str, list[tuple[dict[str, Any], dict[str, Any]]]] = {}
    planes: dict[str, list[dict[str, Any]]] = {}
    for rec in records:
        planes.setdefault(rec.get("plane", ""), []).append(rec)

    def add(req: dict[str, Any] | None, resp: dict[str, Any] | None) -> None:
        key = exchange_identity(req, resp)
        grouped.setdefault(key, []).append((req or {}, resp or {}))

    for plane, items in planes.items():
        ordered = sorted(items, key=lambda r: r.get("seq") or 0)
        if plane in ("yudao-http", "nacos-http", "http"):
            reqs = [r for r in ordered if r.get("direction") == "C2S"]
            resps = [r for r in ordered if r.get("direction") == "S2C"]
            for req, resp in zip(reqs, resps):
                add(req, resp)
            for req in reqs[len(resps):]:
                add(req, None)
            for resp in resps[len(reqs):]:
                add(None, resp)
            continue
        if plane not in ("sdk-grpc", "SDK_GRPC", "grpc"):
            continue

        streams: dict[str, list[dict[str, Any]]] = {}
        for rec in ordered:
            stream = str(rec.get("stream_id") or rec.get("method") or "default")
            streams.setdefault(stream, []).append(rec)

        for stream_items in streams.values():
            pending_requests: list[dict[str, Any]] = []
            pending_pushes: list[dict[str, Any]] = []
            for rec in stream_items:
                direction = rec.get("direction", "")
                typ = rec.get("type", "") or ""
                if direction == "C2S":
                    if typ in CLIENT_ACK_TYPES:
                        want = CLIENT_ACK_TO_PUSH[typ]
                        idx = next(
                            (i for i, p in enumerate(pending_pushes)
                             if (p.get("type") or "") == want),
                            None,
                        )
                        if idx is None:
                            add(rec, None)
                        else:
                            add(pending_pushes.pop(idx), rec)
                        continue
                    pending_requests.append(rec)
                    continue
                if direction != "S2C":
                    continue
                if typ in SERVER_PUSH_TYPES:
                    pending_pushes.append(rec)
                    continue

                corr = rec.get("corr_id")
                idx: int | None = None
                if corr:
                    idx = next(
                        (i for i, r in enumerate(pending_requests) if r.get("corr_id") == corr),
                        None,
                    )
                if idx is None:
                    want = expected_request_type(rec)
                    if typ == "ErrorResponse":
                        # Generic errors do not name their request type. The
                        # closest preceding pending request is the least
                        # ambiguous chronological match.
                        idx = len(pending_requests) - 1 if pending_requests else None
                    else:
                        idx = next(
                            (i for i, r in enumerate(pending_requests)
                             if request_type(r) == want),
                            None,
                        )
                if idx is None and pending_requests:
                    idx = len(pending_requests) - 1
                if idx is None:
                    add(None, rec)
                else:
                    add(pending_requests.pop(idx), rec)
            for req in pending_requests:
                add(req, None)
            for push in pending_pushes:
                add(push, None)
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


def field_shape(value: Any) -> str:
    """Structural signature: field paths and container kinds, never values."""
    if isinstance(value, dict):
        return "{" + ",".join(
            f"{k}:{field_shape(v)}" for k, v in sorted(value.items(), key=lambda kv: str(kv[0]))
        ) + "}"
    if isinstance(value, list):
        return "[" + "|".join(sorted({field_shape(v) for v in value[:8]})) + "]"
    return "leaf"


def percentile(values: list[float], fraction: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    idx = min(len(ordered) - 1, max(0, int(round((len(ordered) - 1) * fraction))))
    return ordered[idx]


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
              "COUNT_MORE": 0, "COUNT_LESS": 0,
              "BASELINE_ONLY": 0, "COMBO_ONLY": 0}
    rows: list[dict[str, str]] = []
    full: list[dict[str, Any]] = []
    latency_rows: list[str] = [
        "plane\texchange\tbaseline_count\tbaseline_p50_ms\tbaseline_p90_ms\tbaseline_max_ms"
        "\tcombo_count\tcombo_p50_ms\tcombo_p90_ms\tcombo_max_ms"
    ]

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
            # Latency is advisory: same exchange, paired C2S/S2C, using the
            # proxy's monotonic elapsed_ns; never feed this into verdicts.
            b_latency: list[float] = []
            c_latency: list[float] = []
            for req, resp in base_pairs:
                if req.get("elapsed_ns") is not None and resp.get("elapsed_ns") is not None:
                    delta_ms = (float(resp["elapsed_ns"]) - float(req["elapsed_ns"])) / 1e6
                    if 0 <= delta_ms < 600000:
                        b_latency.append(delta_ms)
            for req, resp in combo_pairs:
                if req.get("elapsed_ns") is not None and resp.get("elapsed_ns") is not None:
                    delta_ms = (float(resp["elapsed_ns"]) - float(req["elapsed_ns"])) / 1e6
                    if 0 <= delta_ms < 600000:
                        c_latency.append(delta_ms)
            if b_latency or c_latency:
                latency_rows.append("\t".join([
                    plane, exchange,
                    str(len(b_latency)), f"{percentile(b_latency, .5):.2f}",
                    f"{percentile(b_latency, .9):.2f}", f"{percentile(b_latency, 1):.2f}",
                    str(len(c_latency)), f"{percentile(c_latency, .5):.2f}",
                    f"{percentile(c_latency, .9):.2f}", f"{percentile(c_latency, 1):.2f}",
                ]))

            for kind, idx in (("request", 0), ("response", 1)):
                base_items = [payload_of(pair[idx]) for pair in base_pairs]
                combo_items = [payload_of(pair[idx]) for pair in combo_pairs]
                b_by_fp: dict[str, list[dict[str, Any]]] = {}
                c_by_fp: dict[str, list[dict[str, Any]]] = {}
                for item in base_items:
                    b_by_fp.setdefault(fingerprint(item), []).append(item)
                for item in combo_items:
                    c_by_fp.setdefault(fingerprint(item), []).append(item)

                # Same fingerprint: compare raw/normalized equality first, then
                # report count deltas separately. A count delta means both
                # sides emitted the same payload, just a different number of
                # times -- usually test-path divergence, not a wire mismatch.
                for fp in sorted(set(b_by_fp) & set(c_by_fp)):
                    b_item = b_by_fp[fp][0]
                    c_item = c_by_fp[fp][0]
                    b_count, c_count = len(b_by_fp[fp]), len(c_by_fp[fp])
                    raw_v = "RAW_EQUAL" if b_item == c_item else "SEMANTIC_EQUAL"
                    if b_count != c_count:
                        raw_v = "COUNT_MORE" if b_count > c_count else "COUNT_LESS"
                    counts[raw_v] += 1
                    rows.append({
                        "plane": plane, "exchange": exchange, "kind": kind,
                        "verdict": raw_v,
                        "baseline": compact(b_item), "combo": compact(c_item),
                        "baseline_count": str(b_count), "combo_count": str(c_count),
                    })
                    full.append({
                        "plane": plane, "exchange": exchange, "kind": kind,
                        "verdict": raw_v, "baseline": b_item, "combo": c_item,
                    })

                # Unpaired fingerprints: if the field shape is present on the
                # other side this is a value-level MISMATCH; otherwise it is a
                # shape-only difference needing review. Dynamic identifiers are
                # normalized before fingerprinting, so generated names do not
                # become false mismatches.
                b_shapes: dict[str, list[str]] = {}
                c_shapes: dict[str, list[str]] = {}
                for fp in set(b_by_fp) - set(c_by_fp):
                    b_shapes.setdefault(field_shape(b_by_fp[fp][0]), []).append(fp)
                for fp in set(c_by_fp) - set(b_by_fp):
                    c_shapes.setdefault(field_shape(c_by_fp[fp][0]), []).append(fp)
                matched_shapes = set(b_shapes) & set(c_shapes)

                for shape in sorted(matched_shapes):
                    for b_fp, c_fp in zip(sorted(b_shapes[shape]), sorted(c_shapes[shape])):
                        b_item, c_item = b_by_fp[b_fp][0], c_by_fp[c_fp][0]
                        counts["MISMATCH"] += 1
                        rows.append({
                            "plane": plane, "exchange": exchange, "kind": kind,
                            "verdict": "MISMATCH",
                            "baseline": compact(b_item), "combo": compact(c_item),
                            "baseline_count": str(len(b_by_fp[b_fp])),
                            "combo_count": str(len(c_by_fp[c_fp])),
                        })
                        full.append({
                            "plane": plane, "exchange": exchange, "kind": kind,
                            "verdict": "MISMATCH", "baseline": b_item, "combo": c_item,
                        })
                for shape, fps in b_shapes.items():
                    leftover = fps[len(c_shapes.get(shape, [])):] if shape in matched_shapes else fps
                    for fp in sorted(leftover):
                        counts["BASELINE_ONLY"] += 1
                        rows.append({
                            "plane": plane, "exchange": exchange, "kind": kind,
                            "verdict": "BASELINE_ONLY",
                            "baseline": compact(b_by_fp[fp][0]), "combo": "",
                            "baseline_count": str(len(b_by_fp[fp])), "combo_count": "0",
                        })
                for shape, fps in c_shapes.items():
                    leftover = fps[len(b_shapes.get(shape, [])):] if shape in matched_shapes else fps
                    for fp in sorted(leftover):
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
    (out_dir / "latency-summary.tsv").write_text("\n".join(latency_rows) + "\n")
    (out_dir / "response-diff-summary.txt").write_text(
        f"combo={combo}\nCAPTURE_HEALTH={verdict_health}\n"
        + "\n".join(f"{k}={v}" for k, v in counts.items()) + "\n"
        + "VERDICT_SCOPE=RAW_EQUAL/SEMANTIC_EQUAL/COUNT_* are exact-normalized matches; "
        "MISMATCH compares same field shape with different values; "
        "BASELINE_ONLY/COMBO_ONLY are shape-only differences needing review. "
        "Latency is advisory only and never affects verdicts.\n"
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
    print("NOTE: MISMATCH compares same field shape with different values; "
          "COUNT_* means same payload emitted a different number of times; "
          "BASELINE_ONLY/COMBO_ONLY are shape-only differences needing review.")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
