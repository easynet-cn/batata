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
  - pairing is chronological per plane (request i -> response i), matching the
    Nacos HTTP plane; no gRPC stream layer exists for Consul's SDK.
Advisory/report-only: never affects a gate; exit code is 0 for a valid run.
"""
from __future__ import annotations

import base64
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
}
# Values that are identifiers, not semantics.
DYNAMIC_VALUE_KEYS = {
    "id", "accessorid", "secretid", "sessionid", "nodeid", "serviceid",
    "lockid", "checkid", "hash", "contenthash", "token", "policyid", "roleid",
}
SENSITIVE_KEYS = {"token", "secret", "password", "authorization", "x-consul-token"}

_UUID = re.compile(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
_LONG_DEC = re.compile(r"(?<![\w.])\d{12,20}(?![\w.])")
# Suite uses two random-ID shapes (see randomID()/randomName helpers):
#   <stem>-<unixnano> and <stem>-<8 alphanumeric chars>.
_RAND_SUFFIX = re.compile(r"-(?=[0-9a-zA-Z]*\d)[0-9a-zA-Z]{8}(?![0-9a-zA-Z])")
# Test-generated names: <stem>-<unixnano>-<seq> (see randomID() in the suite).
_GEN_NAME = re.compile(r"^(.*?)-\d{12,20}(-\d{1,3})?$")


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
    value = _RAND_SUFFIX.sub("-<rand>", value)
    value = _LONG_DEC.sub("<ts>", value)
    m = _GEN_NAME.match(value)
    if m:
        value = m.group(1) + "-<gen>"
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
    if isinstance(value, str) and key.lower() in DYNAMIC_VALUE_KEYS:
        return norm_str(value)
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
            out[str(k)] = str(v)
    return out


def decode_record(rec: dict[str, Any]) -> dict[str, Any]:
    out: dict[str, Any] = {
        "direction": rec.get("direction", ""),
        "seq": rec.get("seq"),
        "ts": rec.get("ts"),
        "elapsed_ns": rec.get("elapsed_ns"),
        "plane": PLANE,
    }
    headers = redact(headers_map(rec.get("headers", {})))
    raw = base64.b64decode(rec.get("body_b64") or "") if rec.get("body_b64") else b""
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
    """Chronological request->response pairing, grouped by exchange identity."""
    ordered = sorted(records, key=lambda r: r.get("seq") or 0)
    reqs = [r for r in ordered if r.get("direction") == "C2S"]
    resps = [r for r in ordered if r.get("direction") == "S2C"]
    groups: dict[str, list[tuple[dict[str, Any], dict[str, Any]]]] = {}
    for req, resp in zip(reqs, resps):
        groups.setdefault(exchange_identity(req), []).append((req, resp))
    for req in reqs[len(resps):]:
        groups.setdefault(exchange_identity(req), []).append((req, {}))
    for resp in resps[len(reqs):]:
        groups.setdefault("ORPHAN S2C", []).append(({}, resp))
    return groups


def payload_of(rec: dict[str, Any], kind: str) -> dict[str, Any]:
    if kind == "request":
        return {"method": rec.get("method"), "path": path_template(rec.get("path", "")),
                "query": rec.get("query"), "body": rec.get("body")}
    return {"status": rec.get("status"), "headers": rec.get("headers"), "body": rec.get("body")}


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
            b_items = [payload_of(p[idx], kind) for p in bp]
            c_items = [payload_of(p[idx], kind) for p in cp]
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
