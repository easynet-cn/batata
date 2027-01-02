#!/usr/bin/env python3
"""Shared offline decoding and A/B diff engine for compatibility proxy captures.

Both `compat/nacos/sdk-diff/scripts/analyze.py` and
`compat/nacos/yudao/scripts/analyze_captures.py` previously maintained private
copies of the protobuf wire decoder, redaction, normalization, pairing and
verdict engine. The yudao copy drifted and dropped the value-level MISMATCH
branch, so same-shape/different-value response divergences were silently
reported as BASELINE_ONLY / COMBO_ONLY and never reached root-cause triage.

This module is the single source of truth for:
  - raw capture loading and monotonic timing stamps;
  - protobuf Payload / HTTP body decoding and secrets redaction;
  - dynamic-field normalization (configurable per harness, never widened by
    default);
  - request/response pairing strategies (sdk and yudao);
  - fingerprint / field_shape / value-level MISMATCH verdicts;
  - percentile and report writing.

Harness-specific policy lives in CaptureConfig; interpretation never depends on
which harness calls this module.

Usage:
    capture_diff.py --self-test
"""
from __future__ import annotations

import argparse
import base64
import gzip
import json
import re
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any, Callable

# Normalized to <dynamic> everywhere in the decoded tree. Keep these lists
# tight: only fields that are provably per-run/per-request. Never add semantic
# fields (abilityTable, hosts, instanceId, md5, content) just to make a
# MISMATCH disappear -- those are exactly what this report exists to surface.
SENSITIVE_KEYS = frozenset({
    "token", "accesstoken", "refreshtoken", "password", "secret", "authorization",
    "cookie", "credential", "username-password", "accesskey", "secretkey",
})
SDK_DYNAMIC_KEYS = frozenset({
    "requestid", "connectionid", "clientip", "lastreftime",
    "seq", "ts", "timestamp", "lastmodified", "modifytime", "id",
})
YUDAO_DYNAMIC_KEYS = frozenset({
    "requestid", "connectionid", "clientip", "lastreftime",
    "seq", "ts", "timestamp", "lastmodified",
})
SDK_DYNAMIC_VALUE_KEYS = frozenset({
    "dataid", "servicename", "namespace", "namespaceid", "tenant",
    "group", "groupname",
})

_DYNAMIC_UUID = re.compile(
    r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}"
)
_DYNAMIC_HEX_SUFFIX = re.compile(r"(?<=[A-Za-z0-9])-[0-9a-fA-F]{6,8}(?![0-9a-fA-F])")
_DYNAMIC_LONG_DECIMAL = re.compile(r"(?<![\w.])\d{12,19}(?![\w.])")
_DYNAMIC_FORM_VALUE = re.compile(
    r"(?i)([?&]?\b(dataId|serviceName|namespaceId|namespace|groupName|group)=)([^&\r\n]+)"
)

# gRPC response types differ from their request types; mapping is used only for
# response-to-request compatibility, never to redefine the exchange identity.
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

YUDAO_GRPC_RESPONSE_TO_REQUEST = {
    "ServerCheckResponse": "ServerCheckRequest",
    "ConfigQueryResponse": "ConfigQueryRequest",
    "InstanceResponse": "InstanceRequest",
    "ConfigChangeBatchListenResponse": "ConfigBatchListenRequest",
    "SubscribeServiceResponse": "SubscribeServiceRequest",
    "ServiceListResponse": "ServiceListRequest",
    "HealthCheckResponse": "HealthCheckRequest",
    "SetupAckRequest": "ConnectionSetupRequest",
    "NotifySubscriberRequest": "NotifySubscriberRequest",
}

DIFF_COLUMNS = ["plane", "exchange", "kind", "verdict",
                "baseline", "combo", "baseline_count", "combo_count"]
LATENCY_HEADER = (
    "plane\texchange\tbaseline_count\tbaseline_p50_ms\tbaseline_p90_ms\tbaseline_max_ms"
    "\tcombo_count\tcombo_p50_ms\tcombo_p90_ms\tcombo_max_ms"
)
VERDICT_SCOPE = (
    "VERDICT_SCOPE=RAW_EQUAL/SEMANTIC_EQUAL/COUNT_* are exact-normalized matches; "
    "MISMATCH compares same field shape with different values; "
    "BASELINE_ONLY/COMBO_ONLY are shape-only differences needing review. "
    "Latency is advisory only and never affects verdicts."
)


@dataclass(frozen=True)
class CaptureConfig:
    """Per-harness policy for decoding and pairing; code stays shared."""
    planes: tuple[str, ...]
    dynamic_keys: frozenset[str] = SDK_DYNAMIC_KEYS
    dynamic_value_keys: frozenset[str] = SDK_DYNAMIC_VALUE_KEYS
    sensitive_keys: frozenset[str] = SENSITIVE_KEYS
    gzip_http_body: bool = True
    include_corr_id: bool = True
    include_timing_fields: bool = True
    include_counts: bool = True
    include_latency: bool = True
    pair_fn: Callable[[list[dict[str, Any]]], dict[str, list[tuple[dict[str, Any], dict[str, Any]]]]] = field(
        default=lambda recs: pair_records_sdk(recs)
    )


SDK_CONFIG = CaptureConfig(planes=("nacos-http", "sdk-grpc"))
YUDAO_CONFIG = CaptureConfig(
    planes=("yudao-http", "nacos-http", "sdk-grpc"),
    dynamic_keys=YUDAO_DYNAMIC_KEYS,
    dynamic_value_keys=frozenset(),
    include_corr_id=False,
    include_timing_fields=False,
    include_counts=False,
    include_latency=False,
    pair_fn=lambda recs: pair_records_yudao(recs),
)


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


def decode_http_body(raw: bytes, *, gzip_ok: bool = True) -> Any:
    if not raw:
        return ""
    # Nacos/Batata may gzip a JSON response. Capture stays raw; interpretation
    # happens here so gzip is not mistaken for a wire-shape difference.
    if gzip_ok and raw[:2] == b"\x1f\x8b":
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
def is_sensitive(key: str, sensitive_keys: frozenset[str] = SENSITIVE_KEYS) -> bool:
    low = key.lower()
    return any(needle in low for needle in sensitive_keys)


def redact(value: Any, sensitive_keys: frozenset[str] = SENSITIVE_KEYS) -> Any:
    if isinstance(value, dict):
        return {k: ("<redacted>" if is_sensitive(str(k), sensitive_keys)
                    else redact(v, sensitive_keys)) for k, v in value.items()}
    if isinstance(value, list):
        return [redact(v, sensitive_keys) for v in value]
    return value


def normalize_string(value: str) -> str:
    value = _DYNAMIC_UUID.sub("<uuid>", value)
    value = _DYNAMIC_HEX_SUFFIX.sub("-<rand>", value)
    value = _DYNAMIC_LONG_DECIMAL.sub("<ts>", value)
    if any(marker in value for marker in ("<uuid>", "<rand>", "<ts>")):
        value = re.sub(r"-\d{1,3}$", "-<n>", value)
    return value


def normalize_form_body(value: str) -> str:
    return _DYNAMIC_FORM_VALUE.sub(
        lambda m: m.group(1) + normalize_string(m.group(3)), value
    )


def normalize(value: Any, config: CaptureConfig = SDK_CONFIG, key: str = "") -> Any:
    if isinstance(value, dict):
        return {
            str(k): ("<dynamic>" if str(k).lower() in config.dynamic_keys
                     else normalize(v, config, str(k)))
            for k, v in value.items()
        }
    if isinstance(value, list):
        items = [normalize(v, config, key) for v in value]
        try:
            return sorted(items, key=lambda v: json.dumps(v, sort_keys=True, default=str))
        except Exception:
            return items
    if isinstance(value, str) and key.lower() in config.dynamic_value_keys:
        return normalize_string(value)
    if isinstance(value, str) and key.lower() == "body" and "=" in value and config.dynamic_value_keys:
        return normalize_form_body(value)
    return value


def compact(value: Any, limit: int = 600) -> str:
    try:
        s = json.dumps(value, sort_keys=True, separators=(",", ":"), default=str)
    except Exception:
        s = str(value)
    return s if len(s) <= limit else s[: limit - 3] + "..."


def fingerprint(value: Any, config: CaptureConfig = SDK_CONFIG) -> str:
    """Stable key for a normalized payload, used for order-independent matching."""
    return json.dumps(normalize(value, config), sort_keys=True, default=str)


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


def verdict(left: Any, right: Any, config: CaptureConfig = SDK_CONFIG) -> str:
    if left == right:
        return "RAW_EQUAL"
    if normalize(left, config) == normalize(right, config):
        return "SEMANTIC_EQUAL"
    return "MISMATCH"


# ---------------------------------------------------------------------------
# raw record -> decoded record
# ---------------------------------------------------------------------------
def parse_query(raw: str) -> dict[str, str]:
    if not raw:
        return {}
    from urllib.parse import parse_qsl
    return dict(parse_qsl(raw, keep_blank_values=True))


def headers_map(value: Any) -> dict[str, str]:
    out: dict[str, str] = {}
    if isinstance(value, dict):
        for k, v in value.items():
            out[str(k)] = ", ".join(str(x) for x in v) if isinstance(v, list) else str(v)
    return out


def safe_b64(value: Any) -> bytes:
    if not isinstance(value, str) or not value:
        return b""
    try:
        return base64.b64decode(value)
    except Exception:
        return b""


def decode_record(rec: dict[str, Any], config: CaptureConfig = SDK_CONFIG) -> dict[str, Any]:
    plane = rec.get("plane", "")
    out: dict[str, Any] = {
        "plane": plane,
        "direction": rec.get("direction", ""),
        "seq": rec.get("seq"),
        "ts": rec.get("ts"),
    }
    if config.include_timing_fields:
        for key in ("ts_ns", "elapsed_ns", "stream_id", "phase"):
            if key in rec:
                out[key] = rec[key]
    if plane in ("yudao-http", "nacos-http", "http"):
        for key in ("method", "path", "status", "truncated"):
            if key in rec:
                out[key] = rec[key]
        if "query_raw" in rec:
            out["query"] = redact(parse_query(rec["query_raw"]), config.sensitive_keys)
        raw_headers = headers_map(rec.get("headers", {}))
        out["headers"] = redact(raw_headers, config.sensitive_keys)
        raw = safe_b64(rec.get("body_b64"))
        out["body"] = redact(decode_http_body(raw, gzip_ok=config.gzip_http_body),
                             config.sensitive_keys)
        if config.include_corr_id:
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
        out["headers"] = redact(out.get("headers", {}), config.sensitive_keys)
    if config.include_corr_id and isinstance(out.get("body"), dict):
        for name in ("requestId", "request_id"):
            if out["body"].get(name):
                out["corr_id"] = str(out["body"][name])
                break
    out["body"] = normalize(out.get("body"), config)
    return out


# ---------------------------------------------------------------------------
# pairing strategies
# ---------------------------------------------------------------------------
def request_type(rec: dict[str, Any]) -> str:
    typ = rec.get("type", "") or ""
    return CLIENT_ACK_TO_PUSH.get(typ, typ)


def expected_request_type(response: dict[str, Any]) -> str:
    typ = response.get("type", "") or ""
    if typ in SERVER_PUSH_TYPES:
        return typ
    return GRPC_RESPONSE_TO_REQUEST.get(typ, typ)


def response_branch(rec: dict[str, Any] | None) -> str:
    if not rec:
        return "UNMATCHED"
    parts: list[str] = []
    if rec.get("type"):
        parts.append(f"type={rec['type']}")
    if rec.get("status") is not None:
        parts.append(f"status={rec['status']}")
    body = rec.get("body")
    if isinstance(body, dict):
        for key in ("resultCode", "errorCode", "success"):
            if key in body:
                parts.append(f"{key}={body[key]}")
    return "|".join(parts) if parts else "NONE"


def semantic_subtype(rec: dict[str, Any]) -> str:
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
    source = req or resp or {}
    plane = source.get("plane", "")
    method = source.get("method", "") or ""
    if plane in ("sdk-grpc", "SDK_GRPC"):
        return (f"{method}#{request_type(source)}|sub={semantic_subtype(req or source)}"
                f"|branch={response_branch(resp)}")
    return (f"{method} {source.get('path', '') or ''}"
            f"|sub={semantic_subtype(req or source)}|branch={response_branch(resp)}")


def pair_records_sdk(records: list[dict[str, Any]]) -> dict[str, list[tuple[dict[str, Any], dict[str, Any]]]]:
    """Chronological compatible pairing with corr_id, server pushes and acks."""
    grouped: dict[str, list[tuple[dict[str, Any], dict[str, Any]]]] = {}
    planes: dict[str, list[dict[str, Any]]] = {}
    for rec in records:
        planes.setdefault(rec.get("plane", ""), []).append(rec)

    def add(req: dict[str, Any] | None, resp: dict[str, Any] | None) -> None:
        grouped.setdefault(exchange_identity(req, resp), []).append((req or {}, resp or {}))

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
                        idx = next((i for i, p in enumerate(pending_pushes)
                                    if (p.get("type") or "") == want), None)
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
                    idx = next((i for i, r in enumerate(pending_requests)
                                if r.get("corr_id") == corr), None)
                if idx is None:
                    want = expected_request_type(rec)
                    if typ == "ErrorResponse":
                        idx = len(pending_requests) - 1 if pending_requests else None
                    else:
                        idx = next((i for i, r in enumerate(pending_requests)
                                    if request_type(r) == want), None)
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


def yudao_exchange_key(rec: dict[str, Any]) -> str:
    plane = rec.get("plane", "")
    if plane in ("sdk-grpc", "SDK_GRPC"):
        typ = rec.get("type", "") or ""
        canonical = YUDAO_GRPC_RESPONSE_TO_REQUEST.get(typ, typ)
        return f"{rec.get('method', '')}#{canonical}"
    return f"{rec.get('method', '')} {rec.get('path', '')}"


def pair_records_yudao(records: list[dict[str, Any]]) -> dict[str, list[tuple[dict[str, Any], dict[str, Any]]]]:
    """Legacy yudao pairing: FIFO HTTP + per-exchange gRPC, dropping unpaired."""
    requests: dict[str, list[dict[str, Any]]] = {}
    responses: dict[str, list[dict[str, Any]]] = {}
    ordered = sorted(records, key=lambda r: r.get("seq") or 0)
    for rec in ordered:
        key = yudao_exchange_key(rec)
        if rec.get("direction") == "C2S":
            requests.setdefault(key, []).append(rec)
        elif rec.get("direction") == "S2C":
            responses.setdefault(key, []).append(rec)
    grouped: dict[str, list[tuple[dict[str, Any], dict[str, Any]]]] = {}
    if any(r.get("plane") in ("yudao-http", "nacos-http") for r in records):
        http_reqs = [r for r in ordered if r.get("direction") == "C2S"]
        http_resps = [r for r in ordered if r.get("direction") == "S2C"]
        for req, resp in zip(http_reqs, http_resps):
            grouped.setdefault(yudao_exchange_key(req), []).append((req, resp))
        return grouped
    for key, reqs in requests.items():
        grouped[key] = list(zip(reqs, responses.get(key, [])))
    return grouped


def payload_of(rec: dict[str, Any]) -> dict[str, Any]:
    return {k: rec[k] for k in
            ("body", "status", "query", "method", "path", "type", "error", "any_type_url")
            if k in rec}


# ---------------------------------------------------------------------------
# diff engine (single implementation; value-level MISMATCH is never optional)
# ---------------------------------------------------------------------------
def diff_pairs(
    per_plane: dict[str, dict[str, list[tuple[dict[str, Any], dict[str, Any]]]]],
    config: CaptureConfig,
) -> tuple[dict[str, int], list[dict[str, str]], list[dict[str, Any]], list[str]]:
    """Return (counts, rows, full, latency_rows) for paired baseline/combo data."""
    counts = {"RAW_EQUAL": 0, "SEMANTIC_EQUAL": 0, "MISMATCH": 0,
              "COUNT_MORE": 0, "COUNT_LESS": 0,
              "BASELINE_ONLY": 0, "COMBO_ONLY": 0}
    rows: list[dict[str, str]] = []
    full: list[dict[str, Any]] = []
    latency_rows = [LATENCY_HEADER]

    def emit(plane: str, exchange: str, kind: str, v: str,
             b_item: dict[str, Any] | None = None, c_item: dict[str, Any] | None = None,
             b_count: int = 0, c_count: int = 0) -> None:
        counts[v] += 1
        rows.append({
            "plane": plane, "exchange": exchange, "kind": kind, "verdict": v,
            "baseline": compact(b_item) if b_item is not None else "",
            "combo": compact(c_item) if c_item is not None else "",
            "baseline_count": str(b_count), "combo_count": str(c_count),
        })
        full.append({
            "plane": plane, "exchange": exchange, "kind": kind, "verdict": v,
            "baseline": b_item if b_item is not None else "",
            "combo": c_item if c_item is not None else "",
        })

    for plane in config.planes:
        base_groups = per_plane.get(plane, {}).get("base", {})
        combo_groups = per_plane.get(plane, {}).get("combo", {})
        for exchange in sorted(set(base_groups) | set(combo_groups)):
            base_pairs = base_groups.get(exchange, [])
            combo_pairs = combo_groups.get(exchange, [])
            if config.include_latency:
                b_lat: list[float] = []
                c_lat: list[float] = []
                for pairs, dest in ((base_pairs, b_lat), (combo_pairs, c_lat)):
                    for req, resp in pairs:
                        if req.get("elapsed_ns") is not None and resp.get("elapsed_ns") is not None:
                            delta = (float(resp["elapsed_ns"]) - float(req["elapsed_ns"])) / 1e6
                            if 0 <= delta < 600000:
                                dest.append(delta)
                if b_lat or c_lat:
                    latency_rows.append("\t".join([
                        plane, exchange,
                        str(len(b_lat)), f"{percentile(b_lat, .5):.2f}",
                        f"{percentile(b_lat, .9):.2f}", f"{percentile(b_lat, 1):.2f}",
                        str(len(c_lat)), f"{percentile(c_lat, .5):.2f}",
                        f"{percentile(c_lat, .9):.2f}", f"{percentile(c_lat, 1):.2f}",
                    ]))
            for kind, idx in (("request", 0), ("response", 1)):
                b_by_fp: dict[str, list[dict[str, Any]]] = {}
                c_by_fp: dict[str, list[dict[str, Any]]] = {}
                for item in (payload_of(pair[idx]) for pair in base_pairs):
                    b_by_fp.setdefault(fingerprint(item, config), []).append(item)
                for item in (payload_of(pair[idx]) for pair in combo_pairs):
                    c_by_fp.setdefault(fingerprint(item, config), []).append(item)

                for fp in sorted(set(b_by_fp) & set(c_by_fp)):
                    b_item, c_item = b_by_fp[fp][0], c_by_fp[fp][0]
                    b_count, c_count = len(b_by_fp[fp]), len(c_by_fp[fp])
                    v = "RAW_EQUAL" if b_item == c_item else "SEMANTIC_EQUAL"
                    if config.include_counts and b_count != c_count:
                        v = "COUNT_MORE" if b_count > c_count else "COUNT_LESS"
                    emit(plane, exchange, kind, v, b_item, c_item, b_count, c_count)

                # Value-level divergences: same field shape on both sides,
                # different normalized values -> MISMATCH (never silently
                # demoted to *_ONLY). Remaining shapes are structural differences.
                b_shapes: dict[str, list[str]] = {}
                c_shapes: dict[str, list[str]] = {}
                for fp in set(b_by_fp) - set(c_by_fp):
                    b_shapes.setdefault(field_shape(b_by_fp[fp][0]), []).append(fp)
                for fp in set(c_by_fp) - set(b_by_fp):
                    c_shapes.setdefault(field_shape(c_by_fp[fp][0]), []).append(fp)
                matched = set(b_shapes) & set(c_shapes)
                for shape in sorted(matched):
                    for b_fp, c_fp in zip(sorted(b_shapes[shape]), sorted(c_shapes[shape])):
                        emit(plane, exchange, kind, "MISMATCH",
                             b_by_fp[b_fp][0], c_by_fp[c_fp][0],
                             len(b_by_fp[b_fp]), len(c_by_fp[c_fp]))
                for shape, fps in b_shapes.items():
                    leftover = fps[len(c_shapes.get(shape, [])):] if shape in matched else fps
                    for fp in sorted(leftover):
                        emit(plane, exchange, kind, "BASELINE_ONLY",
                             b_by_fp[fp][0], None, len(b_by_fp[fp]), 0)
                for shape, fps in c_shapes.items():
                    leftover = fps[len(b_shapes.get(shape, [])):] if shape in matched else fps
                    for fp in sorted(leftover):
                        emit(plane, exchange, kind, "COMBO_ONLY",
                             None, c_by_fp[fp][0], 0, len(c_by_fp[fp]))
    return counts, rows, full, latency_rows


def classify_proxy_error(message: str) -> str:
    low = message.lower()
    if "dial tcp" in low or "i/o timeout" in low or "unavailable" in low:
        return "dial_timeout"
    if "canceled" in low or "cancelled" in low:
        return "canceled"
    return "other"


def capture_error_stats(records: list[dict[str, Any]]) -> dict[str, int]:
    stats = {"dial_timeout": 0, "canceled": 0, "other": 0}
    for rec in records:
        if rec.get("direction") == "ERROR":
            stats[classify_proxy_error(str(rec.get("error", "")))] += 1
    return stats


def write_jsonl(path: Path, records: list[dict[str, Any]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as handle:
        for rec in records:
            handle.write(json.dumps(rec, sort_keys=True, default=str) + "\n")


def load_raw(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    out: list[dict[str, Any]] = []
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        if not line.strip():
            continue
        try:
            obj = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(obj, dict):
            out.append(obj)
    return out


def write_reports(
    out_dir: Path,
    combo: str,
    counts: dict[str, int],
    rows: list[dict[str, str]],
    full: list[dict[str, Any]],
    health_lines: list[str],
    verdict_health: str,
    latency_rows: list[str] | None = None,
) -> None:
    with (out_dir / "response-diff.tsv").open("w", encoding="utf-8") as handle:
        handle.write("\t".join(DIFF_COLUMNS) + "\n")
        for row in rows:
            handle.write("\t".join(str(row.get(c, "")).replace("\t", " ").replace("\n", " ")
                                   for c in DIFF_COLUMNS) + "\n")
    write_jsonl(out_dir / "response-diff.jsonl", full)
    health_lines = list(health_lines)
    health_lines.append(f"CAPTURE_HEALTH={verdict_health}")
    health_lines.append("# dial_timeout means the proxy lost its upstream connection;")
    health_lines.append("# an empty sdk-grpc plane is INCOMPLETE, not parity. Field verdicts")
    health_lines.append("# remain report-only either way.")
    (out_dir / "capture-health.txt").write_text("\n".join(health_lines) + "\n", encoding="utf-8")
    if latency_rows is not None:
        (out_dir / "latency-summary.tsv").write_text("\n".join(latency_rows) + "\n", encoding="utf-8")
    (out_dir / "response-diff-summary.txt").write_text(
        f"combo={combo}\nCAPTURE_HEALTH={verdict_health}\n"
        + "\n".join(f"{k}={v}" for k, v in counts.items()) + "\n"
        + VERDICT_SCOPE + "\n",
        encoding="utf-8",
    )


def analyze(
    run_dir: Path,
    combo: str,
    config: CaptureConfig = SDK_CONFIG,
    baseline_combo: str = "baseline",
) -> dict[str, int]:
    """Single harness entry point: raw captures -> decoded evidence -> reports."""
    base_caps = run_dir / baseline_combo / "captures"
    combo_caps = run_dir / combo / "captures"
    out_dir = run_dir / combo
    per_plane: dict[str, dict[str, list[tuple[dict[str, Any], dict[str, Any]]]]] = {}
    health_lines = ["plane\tbaseline_dial_timeout\tbaseline_canceled\tbaseline_other"
                    "\tcombo_dial_timeout\tcombo_canceled\tcombo_other"]
    total_dial_timeout = 0
    grpc_counts: dict[str, int] = {}
    for plane in config.planes:
        base_raw = load_raw(base_caps / f"{plane}.jsonl")
        combo_raw = load_raw(combo_caps / f"{plane}.jsonl")
        if plane == "sdk-grpc":
            grpc_counts = {"baseline": len(base_raw), "combo": len(combo_raw)}
        base_decoded = [decode_record(r, config) for r in base_raw]
        combo_decoded = [decode_record(r, config) for r in combo_raw]
        write_jsonl(out_dir / "decoded" / f"{plane}.jsonl", combo_decoded)
        per_plane[plane] = {
            "base": config.pair_fn(base_decoded),
            "combo": config.pair_fn(combo_decoded),
        }
        b_err, c_err = capture_error_stats(base_raw), capture_error_stats(combo_raw)
        total_dial_timeout += b_err["dial_timeout"] + c_err["dial_timeout"]
        health_lines.append("\t".join([
            plane,
            str(b_err["dial_timeout"]), str(b_err["canceled"]), str(b_err["other"]),
            str(c_err["dial_timeout"]), str(c_err["canceled"]), str(c_err["other"]),
        ]))
    health_lines.append(f"sdk-grpc-raw-records\tbaseline={grpc_counts.get('baseline', 0)}"
                        f"\tcombo={grpc_counts.get('combo', 0)}")
    grpc_empty = grpc_counts.get("baseline", 0) == 0 or grpc_counts.get("combo", 0) == 0
    verdict_health = "INCOMPLETE" if total_dial_timeout or grpc_empty else "OK"
    counts, rows, full, latency_rows = diff_pairs(per_plane, config)
    write_reports(out_dir, combo, counts, rows, full, health_lines, verdict_health,
                  latency_rows if config.include_latency else None)
    return counts


# ---------------------------------------------------------------------------
# hermetic self-test: every injected divergence must be caught
# ---------------------------------------------------------------------------
def self_test() -> int:
    with tempfile.TemporaryDirectory(prefix="capture-diff-selftest-") as td:
        root = Path(td)
        for d in ("baseline", "standalone-mysql"):
            (root / d / "captures").mkdir(parents=True)

        def put(combo: str, plane: str, records: list[dict[str, Any]]) -> None:
            write_jsonl(root / combo / "captures" / f"{plane}.jsonl", records)

        def pair(status: int, body: dict[str, Any], seq: int,
                 elapsed_ns: int = 1_000_000) -> list[dict[str, Any]]:
            return [
                {"seq": seq, "plane": "nacos-http", "direction": "C2S", "method": "GET",
                 "path": "/nacos/v2/cs/config", "elapsed_ns": elapsed_ns},
                {"seq": seq + 1, "plane": "nacos-http", "direction": "S2C",
                 "status": status, "elapsed_ns": elapsed_ns + 5_000_000,
                 "body_b64": base64.b64encode(json.dumps(body).encode()).decode()},
            ]

        grpc = [{"seq": 10, "plane": "SDK_GRPC", "direction": "C2S",
                 "type": "ServerCheckRequest"}]
        for combo in ("baseline", "standalone-mysql"):
            put(combo, "nacos-http", pair(200, {"code": 200, "content": "ok"}, 1))
            put(combo, "sdk-grpc", grpc)
        for cfg in (SDK_CONFIG, YUDAO_CONFIG):
            c = analyze(root, "standalone-mysql", cfg)
            assert c["MISMATCH"] == 0 and c["RAW_EQUAL"] >= 1, c

        # Mutant 1: same field shape, different value -> MISMATCH (the P0 bug).
        put("standalone-mysql", "nacos-http", pair(200, {"code": 200, "content": "BAD"}, 1))
        c = analyze(root, "standalone-mysql", SDK_CONFIG)
        assert c["MISMATCH"] == 1, c
        c = analyze(root, "standalone-mysql", YUDAO_CONFIG)
        assert c["MISMATCH"] == 1, c
        summary = (root / "standalone-mysql" / "response-diff-summary.txt").read_text()
        assert "MISMATCH=1" in summary and "CAPTURE_HEALTH=OK" in summary, summary

        # Mutant 2: dynamic requestId alone must stay semantic-equal, not MISMATCH.
        put("standalone-mysql", "nacos-http",
            pair(200, {"code": 200, "content": "ok", "requestId": "other"}, 1))
        c = analyze(root, "standalone-mysql", SDK_CONFIG)
        assert c["MISMATCH"] == 0, c

        # Mutant 3: sensitive key must be redacted in decoded evidence.
        put("standalone-mysql", "nacos-http",
            pair(200, {"code": 200, "content": "ok", "accessToken": "SECRET"}, 1))
        analyze(root, "standalone-mysql", SDK_CONFIG)
        decoded = load_raw(root / "standalone-mysql" / "decoded" / "nacos-http.jsonl")
        assert all("SECRET" not in json.dumps(r) for r in decoded), decoded

        # Mutant 4: distinct field shape -> BASELINE_ONLY / COMBO_ONLY, not MISMATCH.
        put("standalone-mysql", "nacos-http",
            pair(200, {"code": 200, "content": "ok", "extra": 1}, 1))
        c = analyze(root, "standalone-mysql", SDK_CONFIG)
        assert c["MISMATCH"] == 0 and c["BASELINE_ONLY"] >= 1 and c["COMBO_ONLY"] >= 1, c

        # Mutant 5: empty sdk-grpc plane -> INCOMPLETE, absence is not parity.
        put("standalone-mysql", "sdk-grpc", [])
        c = analyze(root, "standalone-mysql", SDK_CONFIG)
        summary = (root / "standalone-mysql" / "response-diff-summary.txt").read_text()
        assert "CAPTURE_HEALTH=INCOMPLETE" in summary, (c, summary)
        put("standalone-mysql", "sdk-grpc", grpc)

        # Mutant 6: gzip HTTP body decodes to the same JSON, not a shape difference.
        import gzip as _gzip
        gz = _gzip.compress(json.dumps({"code": 200, "content": "ok"}).encode())
        put("standalone-mysql", "nacos-http", [
            {"seq": 1, "plane": "nacos-http", "direction": "C2S", "method": "GET",
             "path": "/nacos/v2/cs/config", "elapsed_ns": 1_000_000},
            {"seq": 2, "plane": "nacos-http", "direction": "S2C", "status": 200,
             "elapsed_ns": 6_000_000, "body_b64": base64.b64encode(gz).decode()},
        ])
        c = analyze(root, "standalone-mysql", SDK_CONFIG)
        assert c["MISMATCH"] == 0 and c["RAW_EQUAL"] >= 1, c

        # Mutant 7: percentile matches the sdk-diff reference implementation.
        assert percentile([10, 20, 30, 40], 0.5) == 30.0
        assert percentile([], 0.9) == 0.0
    print("SELF_TEST_PASS mutants=7")
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--self-test", action="store_true")
    args = ap.parse_args(argv)
    return self_test() if args.self_test else 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
