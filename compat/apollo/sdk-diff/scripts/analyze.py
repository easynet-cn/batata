#!/usr/bin/env python3
"""Offline Apollo HTTP wire differ for the advisory sdk-diff harness.

Reads raw C2S/S2C records from the dumb recording proxy:
    <run>/auth-off/<combo>/captures/apollo-http.jsonl
and writes under <run>/auth-off/batata/:
    response-diff.tsv          one row per (exchange, kind, normalized fingerprint)
    response-diff-summary.txt  verdict counts + capture health
    latency-summary.tsv        advisory p50/p90/max from proxy monotonic clocks

Verdict vocabulary matches compat/consul/sdk-diff/scripts/analyze.py:
RAW_EQUAL / SEMANTIC_EQUAL / COUNT_MORE / COUNT_LESS / MISMATCH /
BASELINE_ONLY / COMBO_ONLY.

Apollo profile:
  - generated app/namespace IDs (`test-app-<8hex>`, `test-ns-<8hex>`),
    release keys, timestamps, notification IDs and instance IDs are normalized
    on every string; semantic values (config keys/values, status codes, error
    messages, lock flags) are kept.
  - volatile headers (Date, Content-Length, Set-Cookie, ETag, ...) are dropped;
    Authorization is redacted.
  - long polls are tagged by query keys (`notificationId`, `messages`) so their
    cardinality does not pollute plain exchanges.
  - pairing uses a FIFO pending-request queue so unbalanced long polls cannot
    shift later request/response pairs; the proxy never buffers streaming
    long-poll bodies.
Advisory/report-only: never affects a gate; exit code is 0 for a valid run.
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
from urllib.parse import parse_qsl

PLANE = "apollo-http"

DYNAMIC_KEYS = {
    "releasekey", "notificationid", "instanceid", "timestamp",
    "datachangecreatedtime", "datachangelastmodifiedtime", "lastmodifiedtime",
}
SENSITIVE_KEYS = {"authorization", "token", "secret", "password", "accesskey", "signature"}
VOLATILE_HEADERS = {
    "date", "content-length", "set-cookie", "etag", "last-modified", "connection",
    "keep-alive", "transfer-encoding", "server", "x-powered-by", "x-request-id",
    "x-b3-traceid", "x-b3-spanid", "x-amzn-trace-id",
}

_UUID = re.compile(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
_LONG_DEC = re.compile(r"(?<![\w.])\d{12,20}(?![\w.])")
_RAND_SUFFIX = re.compile(r"-(?=[0-9a-zA-Z]*\d)[0-9a-zA-Z]{8}(?![0-9a-zA-Z])")
# Apollo release keys look like 20261216161908-<hex><8 zeros>.
_RELEASE_KEY = re.compile(r"^\d{14}-[0-9a-f]+$")
_HEX8 = re.compile(r"-[0-9a-fA-F]{8}(?![0-9a-zA-Z])")
_IPV4 = re.compile(r"\b\d{1,3}(?:\.\d{1,3}){3}\b")


def is_sensitive(key: str) -> bool:
    low = key.lower()
    return any(needle in low for needle in SENSITIVE_KEYS)


def redact(value: Any) -> Any:
    if isinstance(value, dict):
        return {k: ("<redacted>" if is_sensitive(str(k)) else redact(v)) for k, v in value.items()}
    if isinstance(value, list):
        return [redact(v) for v in value]
    return value


def norm_str(value: str) -> str:
    value = _UUID.sub("<uuid>", value)
    if _RELEASE_KEY.fullmatch(value):
        return "<release-key>"
    value = _RAND_SUFFIX.sub("-<rand>", value)
    value = _HEX8.sub("-<rand>", value)
    value = _IPV4.sub("<ip>", value)
    value = _LONG_DEC.sub("<ts>", value)
    return value


def normalize(value: Any, key: str = "") -> Any:
    if isinstance(value, dict):
        out: dict[str, Any] = {}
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
    if isinstance(value, str):
        return norm_str(value)
    return value


def decode_body(raw: bytes) -> Any:
    if not raw:
        return None
    text = raw.decode("utf-8", errors="replace")
    stripped = text.lstrip()
    if stripped.startswith(("{", "[")):
        try:
            return json.loads(text)
        except json.JSONDecodeError:
            return text
    if "=" in text and "\n" not in text:
        return dict(parse_qsl(text, keep_blank_values=True))
    return text


def headers_map(value: Any) -> dict[str, str]:
    out: dict[str, str] = {}
    if isinstance(value, dict):
        for k, v in value.items():
            if isinstance(v, list):
                v = v[0] if v else ""
            name = str(k).lower()
            if name in VOLATILE_HEADERS:
                continue
            # Only wire-shape headers are kept; security/cache headers are
            # deployment details and would dominate the shape diff.
            if name not in ("content-type", "content-encoding", "vary", "location"):
                continue
            value = str(v)
            if name == "content-type":
                value = value.split(";", 1)[0].strip()
            out[str(k)] = value if not is_sensitive(name) else "<redacted>"
    return out


def decode_record(rec: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {
        "direction": rec.get("direction", ""),
        "seq": rec.get("seq"),
        "ts": rec.get("ts"),
        "elapsed_ns": rec.get("elapsed_ns"),
        "plane": PLANE,
    }
    headers = headers_map(rec.get("headers", {}))
    raw = base64.b64decode(rec.get("body_b64") or "") if rec.get("body_b64") else b""
    if raw and any(k.lower() == "content-encoding" and "gzip" in str(v).lower()
                   for k, v in (rec.get("headers") or {}).items()
                   for v in ([v] if not isinstance(v, list) else v)):
        try:
            raw = gzip.decompress(raw)
        except OSError:
            pass
    body_raw = redact(decode_body(raw))
    query = dict(parse_qsl(rec.get("query_raw") or "", keep_blank_values=True))
    out.update({
        "method": rec.get("method", ""),
        "path": rec.get("path", ""),
        "path_raw": rec.get("path", ""),
        "status": rec.get("status"),
        "query": {k: (norm_str(v) if isinstance(v, str) else v) for k, v in query.items()},
        "query_raw_map": query,
        "headers": headers,
        "body": normalize(body_raw),
        "body_raw": body_raw,
        # long-poll style exchanges get their own identity below
        "notification": bool("notificationId" in query or "messages" in query),
        "truncated": bool(rec.get("truncated")),
    })
    return out


def path_template(path: str) -> str:
    parts = []
    for p in path.split("/"):
        if not p:
            parts.append(p)
        elif _UUID.fullmatch(p) or _LONG_DEC.fullmatch(p):
            parts.append("<id>")
        else:
            parts.append(norm_str(p))
    return "/".join(parts)


def exchange_identity(req: dict[str, Any]) -> str:
    q = req.get("query", {})
    style = "poll" if req.get("notification") else "plain"
    qkeys = ",".join(sorted(k for k in q if k not in ("notificationId", "messages")))
    return f"{req.get('method', '?')} {path_template(req.get('path', '?'))} [{qkeys}] {style}"


def pair(records: list[dict[str, Any]]) -> dict[str, list[tuple[dict[str, Any], dict[str, Any]]]]:
    """Pair each response with the oldest still-pending request.

    The previous implementation globally zipped all C2S records with all S2C
    records. When long polls leave the two planes unbalanced that silently
    shifts every later pair onto the wrong request, producing phantom diffs.
    A FIFO pending queue keeps interleaved exchanges aligned and leaves truly
    unmatched records as one-sided pairs (which the analyzer drops).
    """
    ordered = sorted(records, key=lambda r: r.get("seq") or 0)
    groups: dict[str, list[tuple[dict[str, Any], dict[str, Any]]]] = {}
    pending: list[dict[str, Any]] = []
    for rec in ordered:
        if rec.get("direction") == "C2S":
            pending.append(rec)
        elif rec.get("direction") == "S2C":
            if pending:
                req = pending.pop(0)
                groups.setdefault(exchange_identity(req), []).append((req, rec))
            else:
                groups.setdefault("ORPHAN S2C", []).append(({}, rec))
    for req in pending:
        groups.setdefault(exchange_identity(req), []).append((req, {}))
    return groups


def payload_of(rec: dict[str, Any], kind: str) -> dict[str, Any]:
    if kind == "request":
        out = {"method": rec.get("method"), "path": path_template(rec.get("path", "")),
               "query": rec.get("query"), "body": rec.get("body")}
        raw = {"method": rec.get("method"), "path": rec.get("path_raw"),
               "query": rec.get("query_raw_map"), "body": rec.get("body_raw")}
    else:
        out = {"status": rec.get("status"), "headers": rec.get("headers"), "body": rec.get("body")}
        raw = {"status": rec.get("status"), "headers": rec.get("headers"), "body": rec.get("body_raw")}
    out["__raw__"] = json.dumps(raw, sort_keys=True, default=str)
    return out


def fingerprint(value: Any) -> str:
    cleaned = {k: v for k, v in value.items() if not k.startswith("__")}
    return json.dumps(normalize(cleaned), sort_keys=True, default=str)


def field_shape(value: Any) -> str:
    if isinstance(value, dict):
        return "{" + ",".join(f"{k}:{field_shape(v)}" for k, v in sorted(value.items())) + "}"
    if isinstance(value, list):
        return "[" + (field_shape(value[0]) if value else "") + "]"
    return type(value).__name__


def compact(value: Any, limit: int = 600) -> str:
    try:
        text = json.dumps(value, sort_keys=True, separators=(",", ":"), default=str)
    except Exception:
        text = str(value)
    return text if len(text) <= limit else text[: limit - 3] + "..."


def percentile(values: list[float], fraction: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    idx = min(len(ordered) - 1, int(round((len(ordered) - 1) * fraction)))
    return ordered[idx]


def load_raw(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    out = []
    for line in path.read_text(errors="replace").splitlines():
        if not line.strip():
            continue
        try:
            out.append(json.loads(line))
        except json.JSONDecodeError:
            continue
    return out


def analyze(run_dir: Path) -> dict[str, int]:
    base_cap = run_dir / "baseline" / "captures" / f"{PLANE}.jsonl"
    combo_cap = run_dir / "batata" / "captures" / f"{PLANE}.jsonl"
    base_raw, combo_raw = load_raw(base_cap), load_raw(combo_cap)
    base, combo = [decode_record(r) for r in base_raw], [decode_record(r) for r in combo_raw]
    counts: Counter[str] = Counter()

    b_groups, c_groups = pair(base), pair(combo)
    diff_rows: list[str] = []
    latency: list[str] = ["group\tcount_baseline\tp50_baseline_ms\tp90_baseline_ms\tmax_baseline_ms\tcount_combo\tp50_combo_ms\tp90_combo_ms\tmax_combo_ms"]
    for group in sorted(set(b_groups) | set(c_groups)):
        # Chronological zip can leave unpaired long polls; drop those pairs
        # instead of emitting null-shape noise. Counts stay in CAPTURE_HEALTH.
        bp = [(q, r) for q, r in b_groups.get(group, []) if r]
        cp = [(q, r) for q, r in c_groups.get(group, []) if r]
        bl = [(r.get("elapsed_ns") or 0) - (q.get("elapsed_ns") or 0) for q, r in bp]
        cl = [(r.get("elapsed_ns") or 0) - (q.get("elapsed_ns") or 0) for q, r in cp]
        bl = [v / 1e6 for v in bl if v > 0]
        cl = [v / 1e6 for v in cl if v > 0]
        latency.append("\t".join([
            group, str(len(bl)), f"{percentile(bl, .5):.1f}", f"{percentile(bl, .9):.1f}", f"{max(bl, default=0):.1f}",
            str(len(cl)), f"{percentile(cl, .5):.1f}", f"{percentile(cl, .9):.1f}", f"{max(cl, default=0):.1f}",
        ]))
        for kind in ("request", "response"):
            b_items = [payload_of(q if kind == "request" else r, kind) for q, r in bp]
            c_items = [payload_of(q if kind == "request" else r, kind) for q, r in cp]
            bf: Counter[str] = Counter(fingerprint(v) for v in b_items)
            cf: Counter[str] = Counter(fingerprint(v) for v in c_items)
            for fp in sorted(set(bf) & set(cf)):
                n_b, n_c = bf[fp], cf[fp]
                b_repr = next(v for v in b_items if fingerprint(v) == fp)
                c_repr = next(v for v in c_items if fingerprint(v) == fp)
                verdict = "RAW_EQUAL" if b_repr["__raw__"] == c_repr["__raw__"] else "SEMANTIC_EQUAL"
                if n_b != n_c:
                    verdict = "COUNT_MORE" if n_b > n_c else "COUNT_LESS"
                counts[verdict] += 1
                diff_rows.append("\t".join([PLANE, group, kind, verdict, compact(b_repr),
                                            compact(c_repr), str(n_b), str(n_c)]))
            b_only = bf - cf
            c_only = cf - bf
            b_shapes: dict[str, list[str]] = {}
            c_shapes: dict[str, list[str]] = {}
            for fp in b_only:
                b_shapes.setdefault(field_shape(json.loads(fp)), []).append(fp)
            for fp in c_only:
                c_shapes.setdefault(field_shape(json.loads(fp)), []).append(fp)
            for shape in sorted(set(b_shapes) & set(c_shapes)):
                for bfp, cfp in zip(sorted(b_shapes[shape]), sorted(c_shapes[shape])):
                    counts["MISMATCH"] += 1
                    diff_rows.append("\t".join([PLANE, group, kind, "MISMATCH", compact(json.loads(bfp)), compact(json.loads(cfp)),
                                                str(bf[bfp]), str(cf[cfp])]))
            for shape, fps in b_shapes.items():
                leftover = fps[len(c_shapes.get(shape, [])):] if shape in c_shapes else fps
                for fp in sorted(leftover):
                    counts["BASELINE_ONLY"] += 1
                    diff_rows.append("\t".join([PLANE, group, kind, "BASELINE_ONLY", compact(json.loads(fp)), "", str(bf[fp]), "0"]))
            for shape, fps in c_shapes.items():
                leftover = fps[len(b_shapes.get(shape, [])):] if shape in b_shapes else fps
                for fp in sorted(leftover):
                    counts["COMBO_ONLY"] += 1
                    diff_rows.append("\t".join([PLANE, group, kind, "COMBO_ONLY", "", compact(json.loads(fp)), "0", str(cf[fp])]))

    out = run_dir / "batata"
    out.mkdir(parents=True, exist_ok=True)
    (out / "response-diff.tsv").write_text(
        "plane\tgroup\tkind\tverdict\tbaseline\tbatata\tbase_n\tcombo_n\n"
        + "\n".join(diff_rows)
        + "\n"
    )
    (out / "latency-summary.tsv").write_text("\n".join(latency) + "\n")
    health = "OK" if base_raw and combo_raw else "INCOMPLETE"
    (out / "response-diff-summary.txt").write_text(
        f"profile=auth-off\ncombo=batata\nplane={PLANE}\nCAPTURE_HEALTH={health}\n"
        f"baseline_records={len(base_raw)}\ncombo_records={len(combo_raw)}\n"
        + "\n".join(f"{k}={v}" for k, v in counts.items())
        + "\nVERDICT_SCOPE=RAW_EQUAL/SEMANTIC_EQUAL/COUNT_* are normalized matches; "
        "MISMATCH compares equal field shapes with different values; "
        "BASELINE_ONLY/COMBO_ONLY are shape-only differences. Latency advisory only.\n"
    )
    return dict(counts)


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    run_dir = Path(argv[1]) / "auth-off"
    counts = analyze(run_dir)
    print("[auth-off] " + " ".join(f"{k}={v}" for k, v in counts.items()))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
