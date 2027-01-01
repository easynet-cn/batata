#!/usr/bin/env python3
"""Deterministic AI HTTP business-scenario driver for Nacos A/B diffing.

Scenarios are derived from upstream Nacos 3.3.2 controller tests at pinned
commit 0663cd1ea4a89409c8facfc2f28f4b9cbedcb00f:
  - console/src/test/java/.../v3/ai/ConsoleSkillControllerTest.java
  - console/src/test/java/.../v3/ai/ConsoleAgentSpecControllerTest.java
  - console/src/test/java/.../v3/ai/ConsoleA2aControllerTest.java
  - ai/src/test/java/.../controller/SkillAdminControllerTest.java

Unlike upstream MockMvc unit tests (which mock proxies), this driver exercises
real server-to-server business behaviour: create -> read back -> publish ->
list/read -> lifecycle transition -> delete. All fixture names use the AB_PREFIX
so upstream's built-in AI seed rows (~2,271 config_info / ~360 ai_resource*)
never pollute the comparison or state delta.

Usage:
    scenarios.py <base_url> <out.jsonl>       # execute steps, record JSONL
    scenarios.py --snapshot <base_url> <out.json>  # filtered AI state snapshot
    scenarios.py --self-test                  # hermetic self-tests
"""
from __future__ import annotations

import hashlib
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

UPSTREAM_COMMIT = "0663cd1ea4a89409c8facfc2f28f4b9cbedcb00f"
AB_PREFIX = "ab-compat-"
NAMESPACE = "public"
TIMEOUT_SECONDS = 25
MAX_RECORD_BODY = 256 * 1024

SKILL_NAME = AB_PREFIX + "skill"
AGENT_SPEC_NAME = AB_PREFIX + "agentspec"
AGENT_NAME = AB_PREFIX + "agent"

SKILL_CARD = json.dumps(
    {
        "name": SKILL_NAME,
        "description": "A/B compatibility fixture skill",
        "skillMd": (
            "---\n"
            f"name: {SKILL_NAME}\n"
            "description: A/B compatibility fixture skill\n"
            "---\n"
            "# AB Compat Skill\n"
            "Deterministic body used by the AI A/B diff harness.\n"
        ),
    },
    separators=(",", ":"),
)

AGENT_SPEC_CARD = json.dumps(
    {
        "name": AGENT_SPEC_NAME,
        "description": "A/B compatibility fixture agentspec",
        "agentSpecMd": (
            "---\n"
            f"name: {AGENT_SPEC_NAME}\n"
            "description: A/B compatibility fixture agentspec\n"
            "---\n"
            "# AB Compat AgentSpec\n"
            "Deterministic body used by the AI A/B diff harness.\n"
        ),
    },
    separators=(",", ":"),
)

# Exact shape used by upstream ConsoleA2aControllerTest.testRegisterAgent.
AGENT_CARD = json.dumps(
    {
        "name": AGENT_NAME,
        "version": "1.0.0",
        "protocolVersion": "1.0",
        "preferredTransport": "http",
        "url": "http://localhost:8080",
    },
    separators=(",", ":"),
)


def _base_form(**fields: str) -> dict[str, str]:
    out = {"namespaceId": NAMESPACE}
    out.update(fields)
    return out


# Each step's form value may use "@from:<step_id>" to reference the previous
# step's `data` scalar (typically a version string). Both sides resolve their
# own value; the analyzer compares the resulting semantic values.
STEPS: list[dict] = [
    # --- Skill lifecycle (ConsoleSkillControllerTest / SkillAdminControllerTest) ---
    {
        "group": "skill",
        "id": "skill_draft_create",
        "method": "POST",
        "path": "/v3/console/ai/skills/draft",
        "form": _base_form(skillName=SKILL_NAME, skillCard=SKILL_CARD),
    },
    {
        "group": "skill",
        "id": "skill_get_detail",
        "method": "GET",
        "path": "/v3/console/ai/skills",
        "query": _base_form(skillName=SKILL_NAME),
    },
    {
        "group": "skill",
        "id": "skill_force_publish",
        "method": "POST",
        "path": "/v3/console/ai/skills/force-publish",
        "form": _base_form(skillName=SKILL_NAME, version="@from:skill_draft_create"),
    },
    {
        "group": "skill",
        "id": "skill_get_version",
        "method": "GET",
        "path": "/v3/console/ai/skills/version",
        "query": _base_form(skillName=SKILL_NAME, version="@from:skill_draft_create"),
    },
    {
        "group": "skill",
        "id": "skill_list",
        "method": "GET",
        "path": "/v3/console/ai/skills/list",
        "query": {"pageNo": "1", "pageSize": "20"},
        "filter_name": SKILL_NAME,
    },
    {
        "group": "skill",
        "id": "skill_online",
        "method": "POST",
        "path": "/v3/console/ai/skills/online",
        "form": _base_form(skillName=SKILL_NAME, version="@from:skill_draft_create"),
    },
    {
        "group": "skill",
        "id": "skill_offline",
        "method": "POST",
        "path": "/v3/console/ai/skills/offline",
        "form": _base_form(skillName=SKILL_NAME, version="@from:skill_draft_create"),
    },
    {
        "group": "skill",
        "id": "skill_delete",
        "method": "DELETE",
        "path": "/v3/console/ai/skills",
        "query": _base_form(skillName=SKILL_NAME),
    },
    # --- AgentSpec lifecycle (ConsoleAgentSpecControllerTest) ---
    {
        "group": "agentspec",
        "id": "agentspec_draft_create",
        "method": "POST",
        "path": "/v3/console/ai/agentspecs/draft",
        # Upstream AgentSpecDraftCreateForm only binds namespaceId/agentSpecName/
        # basedOnVersion/targetVersion and ignores agentSpecCard entirely.
        "form": _base_form(agentSpecName=AGENT_SPEC_NAME),
    },
    {
        "group": "agentspec",
        "id": "agentspec_get_detail",
        "method": "GET",
        "path": "/v3/console/ai/agentspecs",
        "query": _base_form(agentSpecName=AGENT_SPEC_NAME),
    },
    {
        "group": "agentspec",
        "id": "agentspec_force_publish",
        "method": "POST",
        "path": "/v3/console/ai/agentspecs/force-publish",
        "form": _base_form(agentSpecName=AGENT_SPEC_NAME, version="@from:agentspec_draft_create"),
    },
    {
        "group": "agentspec",
        "id": "agentspec_list",
        "method": "GET",
        "path": "/v3/console/ai/agentspecs/list",
        "query": {"pageNo": "1", "pageSize": "20"},
        "filter_name": AGENT_SPEC_NAME,
    },
    {
        "group": "agentspec",
        "id": "agentspec_delete",
        "method": "DELETE",
        "path": "/v3/console/ai/agentspecs",
        "query": _base_form(agentSpecName=AGENT_SPEC_NAME),
    },
    # --- A2A agent card (ConsoleA2aControllerTest) ---
    {
        "group": "a2a",
        "id": "a2a_register",
        "method": "POST",
        "path": "/v3/console/ai/a2a",
        "form": _base_form(
            agentName=AGENT_NAME, agentCard=AGENT_CARD, registrationType="SERVICE"
        ),
    },
    {
        "group": "a2a",
        "id": "a2a_get",
        "method": "GET",
        "path": "/v3/console/ai/a2a",
        "query": _base_form(
            agentName=AGENT_NAME, version="1.0.0", registrationType="SERVICE"
        ),
    },
    {
        "group": "a2a",
        "id": "a2a_list",
        "method": "GET",
        "path": "/v3/console/ai/a2a/list",
        "query": {"namespaceId": NAMESPACE, "agentName": AGENT_NAME, "search": "blur",
                  "pageNo": "1", "pageSize": "10"},
        "filter_name": AGENT_NAME,
    },
    {
        "group": "a2a",
        "id": "a2a_version_list",
        "method": "GET",
        "path": "/v3/console/ai/a2a/version/list",
        "query": _base_form(agentName=AGENT_NAME),
    },
    {
        "group": "a2a",
        "id": "a2a_delete",
        "method": "DELETE",
        "path": "/v3/console/ai/a2a",
        "query": _base_form(
            agentName=AGENT_NAME, version="1.0.0", registrationType="SERVICE"
        ),
    },
]

# Read-only observation only; excluded from behaviour PASS/FAIL verdicts because
# upstream's import sources depend on external GitHub/network availability.
OBSERVATION_STEPS: list[dict] = [
    {
        "group": "import",
        "id": "import_sources",
        "method": "GET",
        "path": "/v3/console/ai/import/sources",
        "query": {},
        "observation_only": True,
    },
]


def encode_form(fields: dict[str, str]) -> bytes:
    return urllib.parse.urlencode(fields, doseq=True).encode("utf-8")


def path_prefix() -> str:
    """Upstream Nacos image defaults to server.servlet.context-path=/nacos;
    batata serves AI routes at the root. Set by run_ab.sh per side."""
    return os.environ.get("NACOS_PATH_PREFIX", "").rstrip("/")


def build_url(base_url: str, path: str, query: dict[str, str] | None) -> str:
    url = base_url.rstrip("/") + path_prefix() + path
    if query:
        url += "?" + urllib.parse.urlencode(query, doseq=True)
    return url


def parse_body(raw: bytes, content_type: str) -> tuple[object | None, str | None]:
    """Return (parsed_json_or_None, raw_text_or_None). Binary bodies are hashed."""
    if not raw:
        return None, ""
    if len(raw) > MAX_RECORD_BODY:
        return None, "sha256:" + hashlib.sha256(raw).hexdigest()
    try:
        return json.loads(raw.decode("utf-8")), None
    except (UnicodeDecodeError, json.JSONDecodeError):
        if "text" in content_type or "json" in content_type or "xml" in content_type:
            return None, raw.decode("utf-8", errors="replace")
        return None, "sha256:" + hashlib.sha256(raw).hexdigest()


def resolve_value(value: str, results_by_id: dict[str, dict]) -> str:
    if not value.startswith("@from:"):
        return value
    ref = value[len("@from:") :]
    prior = results_by_id.get(ref)
    if prior is not None:
        data = prior.get("body_json")
        if isinstance(data, dict) and isinstance(data.get("data"), str):
            return data["data"]
        if isinstance(data, dict) and isinstance(data.get("data"), dict):
            for key in ("version", "targetVersion"):
                if isinstance(data["data"].get(key), str):
                    return data["data"][key]
    # A failed create returns no version; keep going with a deterministic
    # fallback so downstream steps still produce comparable A/B evidence.
    return "1.0.0"


def resolve_step(step: dict, results_by_id: dict[str, dict]) -> dict:
    resolved = dict(step)
    for key in ("form", "query"):
        if key in resolved:
            resolved[key] = {
                k: resolve_value(v, results_by_id) if isinstance(v, str) else v
                for k, v in resolved[key].items()
            }
    return resolved


def execute_step(base_url: str, step: dict, results_by_id: dict[str, dict]) -> dict:
    resolved = resolve_step(step, results_by_id)
    form = resolved.get("form", {})
    query = resolved.get("query", {})
    data = encode_form(form) if form else None
    headers = {}
    if data is not None:
        headers["Content-Type"] = "application/x-www-form-urlencoded"
    req = urllib.request.Request(
        build_url(base_url, resolved["path"], query),
        data=data,
        headers=headers,
        method=resolved["method"],
    )
    started = time.monotonic()
    try:
        with urllib.request.urlopen(req, timeout=TIMEOUT_SECONDS) as resp:
            status = resp.status
            content_type = resp.headers.get("Content-Type", "")
            raw = resp.read()
    except urllib.error.HTTPError as exc:
        status = exc.code
        content_type = exc.headers.get("Content-Type", "")
        raw = exc.read()
    except (urllib.error.URLError, TimeoutError, OSError) as exc:
        return {
            "id": resolved["id"],
            "group": resolved["group"],
            "method": resolved["method"],
            "path": resolved["path"],
            "request_form": form,
            "request_query": query,
            "status": 0,
            "error": f"{type(exc).__name__}: {exc}",
            "body_json": None,
            "body_text": None,
            "elapsed_ms": round((time.monotonic() - started) * 1000, 2),
            "observation_only": bool(resolved.get("observation_only")),
            "filter_name": resolved.get("filter_name"),
        }
    body_json, body_text = parse_body(raw, content_type)
    return {
        "id": resolved["id"],
        "group": resolved["group"],
        "method": resolved["method"],
        "path": resolved["path"],
        "request_form": form,
        "request_query": query,
        "status": status,
        "body_json": body_json,
        "body_text": body_text,
        "elapsed_ms": round((time.monotonic() - started) * 1000, 2),
        "observation_only": bool(resolved.get("observation_only")),
        "filter_name": resolved.get("filter_name"),
    }


def run(base_url: str, out_path: Path) -> list[dict]:
    results: list[dict] = []
    by_id: dict[str, dict] = {}
    for step in STEPS + OBSERVATION_STEPS:
        rec = execute_step(base_url, step, by_id)
        results.append(rec)
        by_id[rec["id"]] = rec
    out_path.parent.mkdir(parents=True, exist_ok=True)
    with out_path.open("w", encoding="utf-8") as fh:
        for rec in results:
            fh.write(json.dumps(rec, sort_keys=True, ensure_ascii=False) + "\n")
    return results


def snapshot(base_url: str) -> dict:
    """Business-visible AI state snapshot, filtered to our AB_PREFIX fixtures."""
    state = {"prefix": AB_PREFIX, "lists": {}, "details": {}}
    list_steps = [s for s in STEPS if s.get("filter_name")]
    for step in list_steps:
        rec = execute_step(base_url, step, {})
        body = rec.get("body_json")
        items = []
        if isinstance(body, dict):
            data = body.get("data")
            container = data if isinstance(data, dict) else body
            for key in ("pageItems", "content", "items", "list"):
                candidate = container.get(key)
                if isinstance(candidate, list):
                    items = candidate
                    break
        name_key = {
            "skill": "name",
            "agentspec": "name",
            "a2a": "agentName",
        }.get(step["group"], "name")
        state["lists"][rec["id"]] = [
            item
            for item in items
            if isinstance(item, dict)
            and str(item.get(name_key, "")).startswith(AB_PREFIX)
        ]
    return state


def self_test() -> int:
    checks = 0

    def ok(cond: bool, label: str) -> None:
        nonlocal checks
        assert cond, label
        checks += 1

    ids = [s["id"] for s in STEPS + OBSERVATION_STEPS]
    ok(len(ids) == len(set(ids)), "step ids unique")
    ok(len({s["group"] for s in STEPS}) >= 3, "at least 3 business groups")
    ok(all(s["method"] in {"GET", "POST", "PUT", "DELETE"} for s in STEPS), "valid methods")
    ok(all(s["path"].startswith("/v3/console/ai/") for s in STEPS), "console AI paths")
    ok(all(AB_PREFIX in json.dumps(s.get("form", {})) or AB_PREFIX in json.dumps(s.get("query", {}))
           or s.get("filter_name") or s.get("observation_only") for s in STEPS + OBSERVATION_STEPS),
       "all steps scoped to AB_PREFIX or observation")
    ok(encode_form({"a": "1", "b": "two words"}) == b"a=1&b=two+words", "form encoding")
    ok(build_url("http://x:8848/", "/v3/console/ai/skills", {"a": "1"})
       == "http://x:8848/v3/console/ai/skills?a=1", "url building")
    parsed, text = parse_body(b'{"code":0,"data":"1.0.0"}', "application/json")
    ok(parsed == {"code": 0, "data": "1.0.0"} and text is None, "json parse")
    parsed, text = parse_body(b"plain text", "text/plain")
    ok(parsed is None and text == "plain text", "text parse")
    parsed, text = parse_body(b"\x00\xffbinary", "application/zip")
    ok(parsed is None and text.startswith("sha256:"), "binary hash")
    prior = {"skill_draft_create": {"body_json": {"code": 0, "data": "1.0.0"}}}
    ok(resolve_value("@from:skill_draft_create", prior) == "1.0.0", "version reference")
    ok(resolve_value("@from:missing_step", prior) == "1.0.0", "version fallback")
    ok(resolve_value("1.0.0", prior) == "1.0.0", "literal value")
    os.environ["NACOS_PATH_PREFIX"] = "/nacos"
    try:
        ok(build_url("http://x:8848", "/v3/console/ai/skills", None)
           == "http://x:8848/nacos/v3/console/ai/skills", "context path prefix")
    finally:
        os.environ.pop("NACOS_PATH_PREFIX", None)
    resolved = resolve_step(
        {"id": "x", "group": "g", "method": "POST", "path": "/p", "form": {"version": "@from:skill_draft_create"}},
        prior,
    )
    ok(resolved["form"]["version"] == "1.0.0", "step resolution")
    ok(json.loads(SKILL_CARD)["name"] == SKILL_NAME, "skill fixture name")
    ok(json.loads(AGENT_SPEC_CARD)["name"] == AGENT_SPEC_NAME, "agentspec fixture name")
    ok(json.loads(AGENT_CARD)["name"] == AGENT_NAME, "a2a fixture name")
    ok(UPSTREAM_COMMIT.startswith("0663cd1e"), "upstream pin")
    print(f"SELF-TEST PASS: {checks} cases")
    return 0


def main(argv: list[str]) -> int:
    if len(argv) == 2 and argv[1] == "--self-test":
        return self_test()
    if len(argv) == 4 and argv[1] == "--snapshot":
        state = snapshot(argv[2])
        out = Path(argv[3])
        out.parent.mkdir(parents=True, exist_ok=True)
        out.write_text(json.dumps(state, indent=2, sort_keys=True, ensure_ascii=False) + "\n")
        print(f"snapshot written: {out}")
        return 0
    if len(argv) == 3:
        run(argv[1], Path(argv[2]))
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
