#!/usr/bin/env python3
"""Offline Consul HTTP wire differ for the advisory sdk-ab harness.

Reads raw C2S/S2C records produced by the simple `consul-http` recording proxy:
    <run>/<acl>/<combo>/captures/consul-http.jsonl
and writes under <run>/<acl>/<combo>/:
    response-diff.tsv          one row per (exchange, kind, normalized fingerprint)
    response-diff-summary.txt  verdict counts + capture health
    latency-summary.tsv        advisory p50/p90/max from proxy monotonic clocks

The proxy is a dumb recorder: all interpretation (JSON decode, redaction,
normalization, pairing, verdicts) lives here. Verdict vocabulary matches
compat/nacos/sdk-diff/scripts/analyze.py:
    RAW_EQUAL / SEMANTIC_EQUAL / COUNT_MORE / COUNT_LESS / MISMATCH /
    BASELINE_ONLY / COMBO_ONLY

Consul profile (what makes this different from the Nacos analyzer):
  - dynamic header keys X-Consul-Index / X-Consul-KnownLeader / X-Consul-LastContact
    and body keys CreateIndex / ModifyIndex / KnownLeader / LastContact are
    normalized; X-Consul-ContentHash too.
  - session/lock IDs, UUIDs, unix-nano test IDs, and generated service/node/key
    names are normalized; semantic values (status, tags, KV value, service port,
    ACL policy rules) are NOT.
  - blocking queries (?index=<n>&wait=<duration>) are tagged as their own
    exchange subtype so long-poll cardinality differences do not create false
    MISMATCHes.
  - C2S/S2C records are paired by the proxy's `req_id`, so concurrent HTTP
    connections and blocking queries never shift the chronological alignment;
    legacy captures without `req_id` fall back to chronological zip.
  - gzip response bodies are decoded before normalization; transport/wall-clock
    headers (Date, Content-Length, Content-Encoding, Vary) are normalized.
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

PLANE = "consul-http"

# Consul dynamic fields: index/hash headers and Raft indexes in bodies.
DYNAMIC_KEYS = {
    "x-consul-index", "x-consul-contenthash", "x-consul-knownleader",
    "x-consul-lastcontact", "createindex", "modifyindex", "knownleader",
    "lastcontact", "raftindex", "lockdelay", "requestid",
    # KV txn `Index` is a CAS / check-index cursor, not a stable wire value.
    "index",
    # Serf Lamport clock on user events: a monotonic timestamp, not a wire value.
    "ltime",
    # Transport / wall-clock headers: not part of the Consul API semantics.
    "date", "content-length", "content-encoding", "vary",
    # Generated leaf certificate metadata: serial, validity window and the
    # trust-domain-bearing SPIFFE URI differ per agent.
    "serialnumber", "validafter", "validbefore", "serviceuri",
}
SENSITIVE_KEYS = {"token", "secret", "password", "authorization", "x-consul-token"}

_UUID = re.compile(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
_LONG_DEC = re.compile(r"(?<![\w.])\d{12,20}(?![\w.])")
# Suite uses two random-ID shapes (see randomID()/randomString helpers):
#   <stem>-<unixnano> and <stem>-<8 lowercase alphanumeric chars>.
_RAND_SUFFIX = re.compile(r"-(?=[0-9a-zA-Z]*\d)[0-9a-zA-Z]{8}(?![0-9a-zA-Z])")
_ALPHA8_SUFFIX = re.compile(r"-([a-z0-9]{8})(?![a-z0-9])")
# Test-generated names: <stem>-<unixnano>-<seq> (see randomID() in the suite).
_GEN_NAME = re.compile(r"^(.*?)-\d{12,20}(-\d{1,3})?$")
# Raft/Serf infrastructure fields that are agent-specific rather than API
# semantics; normalized only on Raft/status exchanges.
_INFRA_KEYS = {
    "address", "id", "name", "node", "stablesince", "version",
    "lastindex", "lastterm", "index",
}
_INFRA_EXCHANGES = (
    "/v1/operator/autopilot/health",
    "/v1/operator/raft/configuration",
    "/v1/status/leader",
    "/v1/status/peers",
)
# Discovered per analyze() run: tokens that appear only in one side's captures
# and therefore are generated `randomString(8)` identifiers (not static words).
_DYNAMIC_SUFFIXES: set[str] = set()


def discover_dynamic_suffixes(base_dec: list[dict[str, Any]], combo_dec: list[dict[str, Any]]) -> set[str]:
    """Find 8-char lowercase suffixes unique to one capture side.

    `randomString(8)` returns lowercase letters/digits and ~7.7% of calls have
    no digit, so `_RAND_SUFFIX` alone misses them. Comparing both runs lets us
    distinguish generated IDs (present in only one side) from static Consul
    vocabulary like `service-defaults` or `mesh-gateway` (present in both).
    """
    def collect(records: list[dict[str, Any]]) -> Counter[str]:
        found: Counter[str] = Counter()
        for rec in records:
            for text in (rec.get("path", ""), str(rec.get("body", "")), str(rec.get("query", ""))):
                for m in _ALPHA8_SUFFIX.finditer(text):
                    found[m.group(1)] += 1
        return found

    a, b = collect(base_dec), collect(combo_dec)
    return {tok for tok in (set(a) | set(b)) if (tok in a) != (tok in b)}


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
    # PEM certificates/keys are freshly generated per agent and carry no API
    # semantics; compare their presence rather than their bytes.
    if "-----BEGIN " in value:
        return "<pem>"
    value = _UUID.sub("<uuid>", value)
    value = _RAND_SUFFIX.sub("-<rand>", value)
    if _DYNAMIC_SUFFIXES:
        value = _ALPHA8_SUFFIX.sub(
            lambda m: "-<rand>" if m.group(1) in _DYNAMIC_SUFFIXES else m.group(0),
            value,
        )
    value = _LONG_DEC.sub("<ts>", value)
    m = _GEN_NAME.match(value)
    if m:
        value = m.group(1) + "-<gen>"
    return value


_B64 = re.compile(r"^[A-Za-z0-9+/]{4,}={0,2}$")


def normalize_base64_json(value: str) -> str:
    """Normalize dynamic IDs inside base64-encoded JSON KV values.

    Semaphore/lock `.lock` keys embed `{"Limit":N,"Holders":{"<uuid>":true}}`,
    so the base64 blob differs between two independent agents even for the
    same holder count. Only rewrite when a dynamic ID is actually present;
    ordinary semantic KV values stay byte-for-byte comparable.
    """
    if not _B64.fullmatch(value):
        return value
    try:
        text = base64.b64decode(value, validate=True).decode("utf-8")
        if not text.lstrip().startswith(("{", "[")):
            return value
        obj = json.loads(text)
    except Exception:
        return value
    if norm_str(text) == text:
        return value
    canonical = norm_str(json.dumps(obj, sort_keys=True, separators=(",", ":")))
    return base64.b64encode(canonical.encode("utf-8")).decode("ascii")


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
        if key.lower() == "value":
            value = normalize_base64_json(value)
        return norm_str(value)
    return value


def decode_body(raw: bytes) -> Any:
    if not raw:
        return None
    # Capture stays raw; gzip is a transport encoding, not a wire-shape diff.
    if raw[:2] == b"\x1f\x8b":
        try:
            raw = gzip.decompress(raw)
        except (OSError, EOFError):
            # Truncated capture (e.g. a client aborted a long poll): keep the
            # raw bytes rather than aborting the whole offline analysis.
            pass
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
            out[str(k)] = str(v)
    return out


def decode_record(rec: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {
        "direction": rec.get("direction", ""),
        "seq": rec.get("seq"),
        "req_id": rec.get("req_id"),
        "ts": rec.get("ts"),
        "elapsed_ns": rec.get("elapsed_ns"),
        "plane": PLANE,
    }
    headers = redact(headers_map(rec.get("headers", {})))
    raw = base64.b64decode(rec.get("body_b64") or "") if rec.get("body_b64") else b""
    # Snapshot uploads are compressed tar archives; decoding them as text can
    # accidentally trip the PEM heuristic. Collapse before generic decoding.
    if (
        rec.get("method") == "PUT"
        and rec.get("path") == "/v1/snapshot"
        and (raw[:2] == b"\x1f\x8b" or raw.startswith(b"meta.json\x00"))
    ):
        body = "<snapshot-archive>"
    else:
        body = normalize(redact(decode_body(raw)))
    query = dict(parse_qsl(rec.get("query_raw") or "", keep_blank_values=True))
    blocking = bool(query.get("index") and query.get("wait"))
    out.update({
        "method": rec.get("method", ""),
        "path": rec.get("path", ""),
        "status": rec.get("status"),
        # Consul query values are often dynamic cursors (cas/index) or generated
        # names. Keep semantic selectors (passing, consistent, recurse, tag
        # filters, dc) but normalize cursor values and generated identifiers.
        "query": {
            k: ("<cursor>" if k.lower() in ("index", "cas", "modify_index", "wait")
                else norm_str(v) if isinstance(v, str) else v)
            for k, v in query.items()
        },
        "headers": {k: ("<dynamic>" if k.lower() in DYNAMIC_KEYS else v) for k, v in headers.items()},
        "body": body,
        "blocking": blocking,
        "truncated": bool(rec.get("truncated")),
    })
    return out


def path_template(path: str) -> str:
    """Collapse UUID / long-decimal path segments so generated IDs do not split exchanges."""
    parts = []
    for p in path.split("/"):
        if not p:
            parts.append(p)
            continue
        if _UUID.fullmatch(p) or _LONG_DEC.fullmatch(p):
            parts.append("<id>")
        else:
            parts.append(norm_str(p))
    return "/".join(parts)


def exchange_identity(req: dict[str, Any]) -> str:
    q = req.get("query", {})
    suffix = "blocking" if req.get("blocking") else "plain"
    # Keep query keys, drop values (they are often generated); index/wait define blocking.
    qkeys = ",".join(sorted(k for k in q if k not in ("index", "wait")))
    return f"{req.get('method', '?')} {path_template(req.get('path', '?'))} [{qkeys}] {suffix}"


def pair(records: list[dict[str, Any]]) -> dict[str, list[tuple[dict[str, Any], dict[str, Any]]]]:
    """Pair C2S requests with S2C responses by `req_id`, grouped by exchange.

    Concurrent HTTP connections and long-poll queries complete out of order,
    so a global chronological zip shifts responses onto unrelated requests.
    Legacy captures without `req_id` keep the old chronological fallback.
    """
    ordered = sorted(records, key=lambda r: r.get("seq") or 0)
    groups: dict[str, list[tuple[dict[str, Any], dict[str, Any]]]] = {}
    if any(r.get("req_id") is not None for r in ordered):
        reqs_by_id: dict[Any, list[dict[str, Any]]] = {}
        resps_by_id: dict[Any, list[dict[str, Any]]] = {}
        unpaired: list[dict[str, Any]] = []
        for rec in ordered:
            rid, direction = rec.get("req_id"), rec.get("direction")
            if rid is None:
                unpaired.append(rec)
            elif direction == "C2S":
                reqs_by_id.setdefault(rid, []).append(rec)
            elif direction == "S2C":
                resps_by_id.setdefault(rid, []).append(rec)
            else:
                unpaired.append(rec)
        for rid, reqs in reqs_by_id.items():
            resps = resps_by_id.get(rid, [])
            for i, req in enumerate(reqs):
                groups.setdefault(exchange_identity(req), []).append((req, resps[i] if i < len(resps) else {}))
            for resp in resps[len(reqs):]:
                groups.setdefault("ORPHAN S2C", []).append(({}, resp))
        for rid, resps in resps_by_id.items():
            if rid not in reqs_by_id:
                for resp in resps:
                    groups.setdefault("ORPHAN S2C", []).append(({}, resp))
        for rec in unpaired:
            if rec.get("direction") == "C2S":
                groups.setdefault(exchange_identity(rec), []).append((rec, {}))
            elif rec.get("direction") == "S2C":
                groups.setdefault("ORPHAN S2C", []).append(({}, rec))
        return groups
    reqs = [r for r in ordered if r.get("direction") == "C2S"]
    resps = [r for r in ordered if r.get("direction") == "S2C"]
    for req, resp in zip(reqs, resps):
        groups.setdefault(exchange_identity(req), []).append((req, resp))
    for req in reqs[len(resps):]:
        groups.setdefault(exchange_identity(req), []).append((req, {}))
    for resp in resps[len(reqs):]:
        groups.setdefault("ORPHAN S2C", []).append(({}, resp))
    return groups


def _is_snapshot_archive(body: Any) -> bool:
    return isinstance(body, str) and (
        body.startswith("\u001f\ufffd\b") or body.startswith("meta.json\u0000")
    )


def _normalize_infra(body: Any, path_only: str) -> Any:
    """Collapse agent-specific Raft/Serf identity fields on status exchanges."""
    if path_only == "/v1/status/leader":
        return "<raft-address>" if body else body
    if path_only == "/v1/status/peers":
        return ["<raft-address>"] * len(body) if isinstance(body, list) else body
    if isinstance(body, dict):
        return {
            k: ("<dynamic>" if k.lower() in _INFRA_KEYS else _normalize_infra(v, path_only))
            for k, v in body.items()
        }
    if isinstance(body, list):
        return [_normalize_infra(v, path_only) for v in body]
    return body


def payload_of(rec: dict[str, Any], kind: str, exchange: str = "") -> dict[str, Any]:
    body = rec.get("body")
    # Snapshot archives embed the server's Raft term/index/state, so two
    # independent agents never produce byte-identical snapshots. Compare only
    # archive presence (the format itself is verified by the Consul tests).
    if _is_snapshot_archive(body):
        body = "<snapshot-archive>"
    if kind == "request":
        return {"method": rec.get("method"), "path": path_template(rec.get("path", "")),
                "query": rec.get("query"), "body": body}
    # Response headers are HTTP infrastructure (server security headers, rate
    # limit counters, diagnostics) and differ even for semantically identical
    # SDK replies. Consul SDK protocol headers (X-Consul-Index / KnownLeader /
    # LastContact) are normalized in decode_record and checked by sdk-ab.
    path_only = exchange.split(" ", 1)[1].split(" [", 1)[0] if " " in exchange else exchange
    if path_only.startswith(_INFRA_EXCHANGES):
        body = _normalize_infra(body, path_only)
    return {"status": rec.get("status"), "body": body}


def fingerprint(value: Any) -> str:
    return json.dumps(normalize(value), sort_keys=True, default=str)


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


def analyze(run_dir: Path, acl: str) -> dict[str, int]:
    base_cap = run_dir / acl / "baseline" / "captures" / f"{PLANE}.jsonl"
    combo_cap = run_dir / acl / "batata" / "captures" / f"{PLANE}.jsonl"
    base_raw, combo_raw = load_raw(base_cap), load_raw(combo_cap)
    global _DYNAMIC_SUFFIXES
    _DYNAMIC_SUFFIXES = set()
    base = [decode_record(r) for r in base_raw]
    combo = [decode_record(r) for r in combo_raw]
    _DYNAMIC_SUFFIXES = discover_dynamic_suffixes(base, combo)
    if _DYNAMIC_SUFFIXES:
        base = [decode_record(r) for r in base_raw]
        combo = [decode_record(r) for r in combo_raw]
    out_dir = run_dir / acl / "batata"  # analyzer output lands with the combo evidence
    out_dir.mkdir(parents=True, exist_ok=True)

    counts = Counter({k: 0 for k in ("RAW_EQUAL", "SEMANTIC_EQUAL", "COUNT_MORE",
                                      "COUNT_LESS", "MISMATCH", "BASELINE_ONLY", "COMBO_ONLY")})
    rows: list[str] = ["plane\texchange\tkind\tverdict\tbaseline\tcombo\tbaseline_count\tcombo_count"]
    latency: list[str] = ["plane\texchange\tbaseline_count\tp50_ms\tp90_ms\tmax_ms\tcombo_count\tp50_ms\tp90_ms\tmax_ms"]

    b_groups, c_groups = pair(base), pair(combo)
    for exchange in sorted(set(b_groups) | set(c_groups)):
        bp, cp = b_groups.get(exchange, []), c_groups.get(exchange, [])
        bl: list[float] = []
        cl: list[float] = []
        for req, resp in bp:
            if req.get("elapsed_ns") is not None and resp.get("elapsed_ns") is not None:
                d = (float(resp["elapsed_ns"]) - float(req["elapsed_ns"])) / 1e6
                if 0 <= d < 600000:
                    bl.append(d)
        for req, resp in cp:
            if req.get("elapsed_ns") is not None and resp.get("elapsed_ns") is not None:
                d = (float(resp["elapsed_ns"]) - float(req["elapsed_ns"])) / 1e6
                if 0 <= d < 600000:
                    cl.append(d)
        if bl or cl:
            latency.append("\t".join([
                PLANE, exchange, str(len(bl)), f"{percentile(bl, .5):.2f}",
                f"{percentile(bl, .9):.2f}", f"{percentile(bl, 1):.2f}",
                str(len(cl)), f"{percentile(cl, .5):.2f}", f"{percentile(cl, .9):.2f}",
                f"{percentile(cl, 1):.2f}",
            ]))

        for kind, idx in (("request", 0), ("response", 1)):
            # Do not compare synthetic empty counterparts from unpaired
            # requests/responses: they would create fake RAW_EQUAL rows.
            b_items = [payload_of(p[idx], kind, exchange) for p in bp if p[idx]]
            c_items = [payload_of(p[idx], kind, exchange) for p in cp if p[idx]]
            b_fp: dict[str, list[dict[str, Any]]] = {}
            c_fp: dict[str, list[dict[str, Any]]] = {}
            for item in b_items:
                b_fp.setdefault(fingerprint(item), []).append(item)
            for item in c_items:
                c_fp.setdefault(fingerprint(item), []).append(item)
            for fp in sorted(set(b_fp) & set(c_fp)):
                b_count, c_count = len(b_fp[fp]), len(c_fp[fp])
                verdict = "RAW_EQUAL" if b_fp[fp][0] == c_fp[fp][0] else "SEMANTIC_EQUAL"
                if b_count != c_count:
                    verdict = "COUNT_MORE" if b_count > c_count else "COUNT_LESS"
                counts[verdict] += 1
                rows.append("\t".join([
                    PLANE, exchange, kind, verdict, compact(b_fp[fp][0]),
                    compact(c_fp[fp][0]), str(b_count), str(c_count),
                ]))
            b_shapes: dict[str, list[str]] = {}
            c_shapes: dict[str, list[str]] = {}
            for fp in set(b_fp) - set(c_fp):
                b_shapes.setdefault(field_shape(b_fp[fp][0]), []).append(fp)
            for fp in set(c_fp) - set(b_fp):
                c_shapes.setdefault(field_shape(c_fp[fp][0]), []).append(fp)
            for shape in sorted(set(b_shapes) & set(c_shapes)):
                for b_k, c_k in zip(sorted(b_shapes[shape]), sorted(c_shapes[shape])):
                    counts["MISMATCH"] += 1
                    rows.append("\t".join([
                        PLANE, exchange, kind, "MISMATCH", compact(b_fp[b_k][0]),
                        compact(c_fp[c_k][0]), str(len(b_fp[b_k])), str(len(c_fp[c_k])),
                    ]))
            for shape, fps in b_shapes.items():
                leftover = fps[len(c_shapes.get(shape, [])):] if shape in c_shapes else fps
                for fp in sorted(leftover):
                    counts["BASELINE_ONLY"] += 1
                    rows.append("\t".join([PLANE, exchange, kind, "BASELINE_ONLY",
                                           compact(b_fp[fp][0]), "", str(len(b_fp[fp])), "0"]))
            for shape, fps in c_shapes.items():
                leftover = fps[len(b_shapes.get(shape, [])):] if shape in b_shapes else fps
                for fp in sorted(leftover):
                    counts["COMBO_ONLY"] += 1
                    rows.append("\t".join([PLANE, exchange, kind, "COMBO_ONLY", "",
                                           compact(c_fp[fp][0]), "0", str(len(c_fp[fp]))]))

    (out_dir / "response-diff.tsv").write_text("\n".join(rows) + "\n")
    (out_dir / "latency-summary.tsv").write_text("\n".join(latency) + "\n")
    health = "OK" if base_raw and combo_raw else "INCOMPLETE"
    (out_dir / "response-diff-summary.txt").write_text(
        f"acl={acl}\ncombo=batata\nplane={PLANE}\nCAPTURE_HEALTH={health}\n"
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
    run_dir = Path(argv[1])
    totals: Counter[str] = Counter()
    for acl in ("acl-off", "acl-on"):
        if not (run_dir / acl / "baseline" / "captures" / f"{PLANE}.jsonl").exists():
            print(f"warn: missing {acl} baseline captures", file=sys.stderr)
            continue
        counts = analyze(run_dir, acl)
        totals.update(counts)
        print(f"[{acl}] " + " ".join(f"{k}={v}" for k, v in counts.items()))
    print("[total] " + " ".join(f"{k}={v}" for k, v in sorted(totals.items())))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
