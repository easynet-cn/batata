#!/usr/bin/env python3
"""Deterministic AI HTTP business-scenario driver for Nacos A/B diffing.

Scenarios are derived from upstream Nacos 3.3.2 controller / registry / importer
tests at pinned commit 0663cd1ea4a89409c8facfc2f28f4b9cbedcb00f:
  - console/src/test/java/.../v3/ai/ConsoleSkillControllerTest.java
  - console/src/test/java/.../v3/ai/ConsoleAgentSpecControllerTest.java
  - console/src/test/java/.../v3/ai/ConsoleA2aControllerTest.java
  - ai/src/test/java/.../controller/SkillAdminControllerTest.java
  - ai/src/test/java/.../utils/{Skill,AgentSpec}ZipParserTest.java
  - ai-registry-adaptor/src/test/java/.../SkillsRegistryControllerTest.java
  - ai/src/test/java/.../importer/*Test.java

Unlike upstream MockMvc unit tests (which mock proxies), this driver exercises
real server-to-server business behaviour across five surfaces:
  1. Console CRUD + multipart ZIP upload/precheck/batch/download
  2. `.well-known/skills` and `.well-known/agent-skills` discovery protocol
  3. Hermetic `import` search -> validate -> execute via a local MCP Registry stub
  4. `/v3/client/ai/*` runtime read surface
  5. Post-restart readback (persistence consistency)

All fixture names use AB_PREFIX so upstream's built-in AI seed rows
(~2,271 config_info / ~360 ai_resource*) never pollute the comparison.
"""
from __future__ import annotations

import hashlib
import io
import json
import os
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile
from pathlib import Path

UPSTREAM_COMMIT = "0663cd1ea4a89409c8facfc2f28f4b9cbedcb00f"
AB_PREFIX = "ab-compat-"
NAMESPACE = "public"
TIMEOUT_SECONDS = 30
MAX_RECORD_BODY = 256 * 1024

SKILL_NAME = AB_PREFIX + "skill"
AGENT_SPEC_NAME = AB_PREFIX + "agentspec"
AGENT_NAME = AB_PREFIX + "agent"
ZIP_SKILL_NAME = AB_PREFIX + "zip-skill"
ZIP_BATCH_1 = AB_PREFIX + "batch-1"
ZIP_BATCH_2 = AB_PREFIX + "batch-2"
ZIP_SPEC_NAME = AB_PREFIX + "zip-agentspec"
IMPORT_SOURCE_ID = "mcp-registry-protocol"
IMPORT_MCP_NAME = AB_PREFIX + "import-mcp"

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


def make_zip(entries: dict[str, bytes]) -> bytes:
    """Deterministic zip bytes (fixed DOS timestamp, no compression variance)."""
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", compression=zipfile.ZIP_DEFLATED) as zf:
        for name in sorted(entries):
            info = zipfile.ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = 0o644 << 16
            zf.writestr(info, entries[name])
    return buf.getvalue()


def _skill_md(name: str, description: str, body: str, version: str | None = None) -> bytes:
    header = f"---\nname: {name}\ndescription: {description}\n"
    if version:
        header += f"version: {version}\n"
    return (header + "---\n" + body).encode("utf-8")


SKILL_SINGLE_ZIP = make_zip(
    {
        "SKILL.md": _skill_md(
            ZIP_SKILL_NAME,
            "A/B deterministic ZIP-uploaded skill",
            "# ZIP Skill\nDeterministic body with a nested resource.\n",
            version="1.0.0",
        ),
        "scripts/run.sh": b"#!/bin/sh\necho ab-compat-skill\n",
    }
)
SKILL_BATCH_ZIP = make_zip(
    {
        f"{ZIP_BATCH_1}/SKILL.md": _skill_md(
            ZIP_BATCH_1, "A/B batch skill 1", "# Batch Skill 1\n"
        ),
        f"{ZIP_BATCH_1}/scripts/run.sh": b"#!/bin/sh\necho batch-1\n",
        f"{ZIP_BATCH_2}/SKILL.md": _skill_md(
            ZIP_BATCH_2, "A/B batch skill 2", "# Batch Skill 2\n"
        ),
    }
)
AGENTSPEC_SINGLE_ZIP = make_zip(
    {
        "manifest.json": json.dumps(
            {
                "version": "1.0",
                "description": "A/B deterministic ZIP-uploaded agentspec",
                "worker": {"suggested_name": ZIP_SPEC_NAME},
            },
            separators=(",", ":"),
        ).encode("utf-8"),
        "config/SOUL.md": b"AB compat agentspec soul\n",
        "config/AGENTS.md": b"AB compat agentspec agents\n",
        "config/IDENTITY.md": b"AB compat agentspec identity\n",
        "config/MEMORY.md": b"AB compat agentspec memory\n",
        "crons/jobs.json": b"[]",
        "tool-analysis.json": b"{}",
    }
)


def encode_form(fields: dict[str, str]) -> bytes:
    return urllib.parse.urlencode(fields, doseq=True).encode("utf-8")


def encode_multipart(fields: dict[str, str], files: dict[str, tuple[str, bytes]]) -> tuple[bytes, str]:
    boundary = "----AiDiffBoundary7MA4YWxkTrZu0gW"
    chunks: list[bytes] = []
    for key, value in fields.items():
        chunks.append(
            f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="{key}"\r\n\r\n'
            f"{value}\r\n".encode("utf-8")
        )
    for key, (filename, content) in files.items():
        chunks.append(
            f"--{boundary}\r\n"
            f'Content-Disposition: form-data; name="{key}"; filename="{filename}"\r\n'
            "Content-Type: application/zip\r\n\r\n".encode("utf-8")
            + content
            + b"\r\n"
        )
    chunks.append(f"--{boundary}--\r\n".encode("utf-8"))
    return b"".join(chunks), f"multipart/form-data; boundary={boundary}"


def path_prefix(surface: str = "console") -> str:
    """Upstream console 8080 serves at '/', upstream server 8848 at '/nacos';
    batata serves console/admin/registry at '/nacos'. Set per side by run_ab.sh."""
    key = {"admin": "NACOS_ADMIN_PREFIX", "registry": "NACOS_REGISTRY_PREFIX"}.get(
        surface, "NACOS_PATH_PREFIX"
    )
    return os.environ.get(key, os.environ.get("NACOS_PATH_PREFIX", "")).rstrip("/")


def surface_base_url(base_url: str, surface: str) -> str:
    if surface == "admin":
        return os.environ.get("AI_DIFF_ADMIN_URL", base_url)
    if surface == "registry":
        return os.environ.get("AI_DIFF_REGISTRY_URL", base_url)
    return os.environ.get("AI_DIFF_CONSOLE_URL", base_url)


def build_url(base_url: str, path: str, query: dict[str, str] | None,
              surface: str = "console") -> str:
    url = surface_base_url(base_url, surface).rstrip("/") + path_prefix(surface) + path
    if query:
        url += "?" + urllib.parse.urlencode(query, doseq=True)
    return url


def parse_body(raw: bytes, content_type: str) -> tuple[object | None, str | None]:
    """Return (parsed_json_or_None, raw_text_or_None). Zip bodies are reduced to
    canonical entry digests so zip metadata/timestamps never skew comparisons."""
    if not raw:
        return None, ""
    if raw[:2] == b"PK" and zipfile.is_zipfile(io.BytesIO(raw)):
        with zipfile.ZipFile(io.BytesIO(raw)) as zf:
            entries = {
                name: hashlib.sha256(zf.read(name)).hexdigest()
                for name in sorted(zf.namelist())
                if not name.endswith("/")
            }
        return {"__zip_entries__": entries}, None
    if len(raw) > MAX_RECORD_BODY:
        return None, "sha256:" + hashlib.sha256(raw).hexdigest()
    try:
        return json.loads(raw.decode("utf-8")), None
    except (UnicodeDecodeError, json.JSONDecodeError):
        if "text" in content_type or "json" in content_type or "xml" in content_type:
            return None, raw.decode("utf-8", errors="replace")
        return None, "sha256:" + hashlib.sha256(raw).hexdigest()


def resolve_value(value: str, results_by_id: dict[str, dict]) -> str:
    if value.startswith("@from_json:"):
        # Syntax: @from_json:<step_id>:<dotted.path> -> compact JSON string.
        ref, _, dotted = value[len("@from_json:") :].partition(":")
        prior = results_by_id.get(ref, {})
        node: object = prior.get("body_json")
        for part in dotted.split("."):
            if isinstance(node, dict):
                node = node.get(part)
            else:
                node = None
                break
        if node is None:
            return "[]"
        if isinstance(node, str):
            return node
        return json.dumps(node, separators=(",", ":"), ensure_ascii=False)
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
    files = resolved.get("files", {})
    surface = resolved.get("surface", "console")
    headers = {}
    if files:
        data, headers["Content-Type"] = encode_multipart(form, files)
    elif form:
        data = encode_form(form)
        headers["Content-Type"] = "application/x-www-form-urlencoded"
    else:
        data = None
    req = urllib.request.Request(
        build_url(base_url, resolved["path"], query, surface),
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
            "surface": surface,
            "method": resolved["method"],
            "path": resolved["path"],
            "request_form": form,
            "request_query": query,
            "request_files": sorted(files),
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
        "surface": surface,
        "method": resolved["method"],
        "path": resolved["path"],
        "request_form": form,
        "request_query": query,
        "request_files": sorted(files),
        "status": status,
        "body_json": body_json,
        "body_text": body_text,
        "elapsed_ms": round((time.monotonic() - started) * 1000, 2),
        "observation_only": bool(resolved.get("observation_only")),
        "filter_name": resolved.get("filter_name"),
        "dynamic_keys": resolved.get("dynamic_keys", []),
    }


def _active_steps() -> list[dict]:
    """Import pipeline requires the local stub; skip those steps when absent."""
    if os.environ.get("AI_DIFF_IMPORT_STUB", "") == "1":
        return STEPS + OBSERVATION_STEPS
    return [s for s in STEPS + OBSERVATION_STEPS if s["group"] != "import"]


STEPS: list[dict] = [
    # --- Console Skill lifecycle (ConsoleSkillControllerTest / SkillAdminControllerTest) ---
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
    # --- Layer 1: ZIP upload / precheck / batch / download (admin surface) ---
    {
        "group": "zip",
        "surface": "admin",
        "id": "skill_zip_precheck",
        "method": "POST",
        "path": "/v3/admin/ai/skills/upload/precheck",
        "form": _base_form(),
        "files": {"file": ("skill.zip", SKILL_SINGLE_ZIP)},
    },
    {
        "group": "zip",
        "surface": "admin",
        "id": "skill_zip_upload",
        "method": "POST",
        "path": "/v3/admin/ai/skills/upload",
        "form": _base_form(autoPublishIfNew="true"),
        "files": {"file": ("skill.zip", SKILL_SINGLE_ZIP)},
    },
    {
        "group": "zip",
        "surface": "admin",
        "id": "skill_zip_get_detail",
        "method": "GET",
        "path": "/v3/admin/ai/skills",
        "query": _base_form(skillName=ZIP_SKILL_NAME),
    },
    {
        "group": "zip",
        "surface": "admin",
        # Upstream .well-known discovery only exports PUBLIC online skills.
        # Make the ZIP fixture public so the file-serving routes have real
        # content to compare instead of exercising two 404s.
        "id": "zip_skill_scope_public",
        "method": "PUT",
        "path": "/v3/admin/ai/skills/scope",
        "form": _base_form(skillName=ZIP_SKILL_NAME, scope="PUBLIC"),
    },
    {
        "group": "zip",
        "surface": "admin",
        "id": "skill_zip_version_download",
        "method": "GET",
        "path": "/v3/admin/ai/skills/version/download",
        "query": _base_form(skillName=ZIP_SKILL_NAME, version="@from:skill_zip_get_detail"),
    },
    {
        "group": "zip",
        "surface": "admin",
        "id": "skill_zip_batch_upload",
        "method": "POST",
        "path": "/v3/admin/ai/skills/upload/batch",
        "form": _base_form(),
        "files": {"file": ("skills-batch.zip", SKILL_BATCH_ZIP)},
    },
    {
        "group": "zip",
        "surface": "admin",
        "id": "agentspec_zip_upload",
        "method": "POST",
        "path": "/v3/admin/ai/agentspecs/upload",
        "form": _base_form(overwrite="true"),
        "files": {"file": ("agentspec.zip", AGENTSPEC_SINGLE_ZIP)},
    },
    {
        "group": "zip",
        "surface": "admin",
        "id": "agentspec_zip_get_detail",
        "method": "GET",
        "path": "/v3/admin/ai/agentspecs",
        "query": _base_form(agentSpecName=ZIP_SPEC_NAME),
    },
    # ZIP upload creates a draft on both sides; publish it so the client
    # runtime read surface can be compared on an online version.
    {
        "group": "zip",
        "surface": "admin",
        "id": "agentspec_zip_force_publish",
        "method": "POST",
        "path": "/v3/admin/ai/agentspecs/force-publish",
        "form": _base_form(
            agentSpecName=ZIP_SPEC_NAME,
            version="@from_json:agentspec_zip_get_detail:data.editingVersion",
        ),
    },
    # --- Layer 4: client runtime read surface ---
    {
        "group": "client",
        "surface": "admin",
        "id": "client_skill_get",
        "method": "GET",
        "path": "/v3/client/ai/skills",
        "query": _base_form(name=ZIP_SKILL_NAME, version="@from:skill_zip_get_detail"),
    },
    {
        "group": "client",
        "surface": "admin",
        "id": "client_skill_search",
        "method": "GET",
        "path": "/v3/client/ai/skills/search",
        "query": {"namespaceId": NAMESPACE, "keyword": ZIP_SKILL_NAME,
                  "pageNo": "1", "pageSize": "10"},
        "filter_name": ZIP_SKILL_NAME,
        # Upstream's ~360 imported seed skills dominate search ranking and
        # page limits; Batata intentionally does not vendor that corpus.
        "observation_only": True,
    },
    {
        "group": "client",
        "surface": "admin",
        "id": "client_agentspec_get",
        "method": "GET",
        "path": "/v3/client/ai/agentspecs",
        "query": _base_form(name=ZIP_SPEC_NAME),
    },
    # --- Layer 2: .well-known skills discovery protocol ---
    {
        "group": "wellknown",
        "surface": "registry",
        "id": "wellknown_skills_index",
        "method": "GET",
        "path": "/registry/public/.well-known/skills/index.json",
        "query": {},
        "filter_name": ZIP_SKILL_NAME,
    },
    {
        "group": "wellknown",
        "surface": "registry",
        "id": "wellknown_agent_skills_index",
        "method": "GET",
        "path": "/registry/public/.well-known/agent-skills/index.json",
        "query": {},
        "filter_name": ZIP_SKILL_NAME,
    },
    {
        "group": "wellknown",
        "surface": "registry",
        "id": "wellknown_skill_md",
        "method": "GET",
        "path": f"/registry/public/.well-known/skills/{ZIP_SKILL_NAME}/SKILL.md",
        "query": {},
    },
    {
        "group": "wellknown",
        "surface": "registry",
        "id": "wellknown_agent_skills_md",
        "method": "GET",
        "path": f"/registry/public/.well-known/agent-skills/{ZIP_SKILL_NAME}/SKILL.md",
        "query": {},
    },
    {
        "group": "wellknown",
        "surface": "registry",
        "id": "wellknown_skill_nested_file",
        "method": "GET",
        "path": f"/registry/public/.well-known/skills/{ZIP_SKILL_NAME}/scripts/run.sh",
        "query": {},
    },
    {
        "group": "wellknown",
        "surface": "registry",
        "id": "wellknown_registry_search",
        "method": "GET",
        "path": "/registry/public/api/search",
        "query": {"keyword": ZIP_SKILL_NAME, "pageNo": "1", "pageSize": "10"},
        "filter_name": ZIP_SKILL_NAME,
        # Same seed-corpus ranking/limit skew as client_skill_search.
        "observation_only": True,
    },
    # --- Layer 5a: extended lifecycle on the ZIP skill ---
    {
        "group": "lifecycle",
        "surface": "admin",
        "id": "lifecycle_skill_offline",
        "method": "POST",
        "path": "/v3/admin/ai/skills/offline",
        "form": _base_form(skillName=ZIP_SKILL_NAME, version="@from:skill_zip_get_detail"),
    },
    {
        "group": "lifecycle",
        "surface": "admin",
        "id": "lifecycle_skill_online",
        "method": "POST",
        "path": "/v3/admin/ai/skills/online",
        "form": _base_form(skillName=ZIP_SKILL_NAME, version="@from:skill_zip_get_detail"),
    },
    # --- Layer 3: hermetic import pipeline (local MCP Registry stub) ---
    {
        "group": "import",
        "surface": "admin",
        "id": "import_admin_sources",
        "method": "GET",
        "path": "/v3/admin/ai/import/sources",
        "query": {"resourceType": "mcp"},
    },
    {
        "group": "import",
        "surface": "admin",
        "id": "import_search",
        "method": "POST",
        "path": "/v3/admin/ai/import/search",
        "form": {"resourceType": "mcp", "sourceId": IMPORT_SOURCE_ID,
                 "query": AB_PREFIX, "limit": "10"},
    },
    {
        "group": "import",
        "surface": "admin",
        "id": "import_validate",
        "method": "POST",
        "path": "/v3/admin/ai/import/validate",
        "form": {"resourceType": "mcp", "sourceId": IMPORT_SOURCE_ID,
                 "selectedItems": "@from_json:import_search:data.items"},
    },
    {
        "group": "import",
        "surface": "admin",
        "id": "import_execute",
        "method": "POST",
        "path": "/v3/admin/ai/import/execute",
        "form": {"resourceType": "mcp", "sourceId": IMPORT_SOURCE_ID,
                 "selectedItems": "@from_json:import_search:data.items",
                 "validationToken": "@from_json:import_validate:data.validationToken"},
    },
    {
        "group": "import",
        "id": "import_console_sources",
        "method": "GET",
        "path": "/v3/console/ai/import/sources",
        "query": {},
    },
    {
        "group": "import",
        "id": "import_console_search",
        "method": "POST",
        "path": "/v3/console/ai/import/search",
        "form": {"resourceType": "mcp", "sourceId": IMPORT_SOURCE_ID,
                 "query": AB_PREFIX, "limit": "10"},
    },
    {
        "group": "import",
        "surface": "admin",
        "id": "import_mcp_get",
        "method": "GET",
        "path": "/v3/admin/ai/mcp",
        "query": _base_form(mcpName=IMPORT_MCP_NAME),
    },
]

# Read-only steps executed after restarting both servers (Layer 5b).
READBACK_STEPS: list[dict] = [
    {
        "group": "readback",
        "surface": "admin",
        "id": "readback_skill_detail",
        "method": "GET",
        "path": "/v3/admin/ai/skills",
        "query": _base_form(skillName=ZIP_SKILL_NAME),
        # Upstream SkillDownloadCountManager accumulates download events in
        # memory and flushes every 10s (plus @PreDestroy), so the post-restart
        # counter depends on shutdown timing. Batata persists synchronously.
        "dynamic_keys": ["downloadCount"],
    },
    {
        "group": "readback",
        "surface": "admin",
        "id": "readback_agentspec_detail",
        "method": "GET",
        "path": "/v3/admin/ai/agentspecs",
        "query": _base_form(agentSpecName=ZIP_SPEC_NAME),
    },
    {
        "group": "readback",
        "surface": "registry",
        "id": "readback_wellknown_index",
        "method": "GET",
        "path": "/registry/public/.well-known/skills/index.json",
        "query": {},
        "filter_name": ZIP_SKILL_NAME,
    },
    {
        "group": "readback",
        "surface": "admin",
        "id": "readback_skill_list",
        "method": "GET",
        "path": "/v3/admin/ai/skills/list",
        "query": {"pageNo": "1", "pageSize": "20"},
        "filter_name": AB_PREFIX,
        # Upstream's built-in seed corpus fills page 1; OBSERVATION only.
        "observation_only": True,
    },
    {
        "group": "readback",
        "surface": "admin",
        "id": "readback_agentspec_list",
        "method": "GET",
        "path": "/v3/admin/ai/agentspecs/list",
        "query": {"pageNo": "1", "pageSize": "20"},
        "filter_name": AB_PREFIX,
        # Upstream's built-in seed corpus fills page 1; OBSERVATION only.
        "observation_only": True,
    },
    {
        "group": "readback",
        "surface": "admin",
        "id": "readback_mcp_get",
        "method": "GET",
        "path": "/v3/admin/ai/mcp",
        "query": _base_form(mcpName=IMPORT_MCP_NAME),
        # Upstream loses backendEndpoints/frontendEndpoints after restart while
        # remoteServerConfig persists; Batata reconstructs both from storage.
        "observation_only": True,
    },
]

OBSERVATION_STEPS: list[dict] = []


def run(base_url: str, out_path: Path, steps: list[dict] | None = None) -> list[dict]:
    results: list[dict] = []
    by_id: dict[str, dict] = {}
    for step in (steps if steps is not None else _active_steps()):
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
            for key in ("pageItems", "content", "items", "list", "skills"):
                candidate = container.get(key)
                if isinstance(candidate, list):
                    items = candidate
                    break
        name_key = {
            "skill": "name",
            "agentspec": "name",
            "a2a": "agentName",
            "wellknown": "name",
            "client": "name",
            "readback": "name",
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

    ids = [s["id"] for s in STEPS + READBACK_STEPS + OBSERVATION_STEPS]
    ok(len(ids) == len(set(ids)), "step ids unique")
    ok(len({s["group"] for s in STEPS}) >= 7, "at least 7 business groups")
    ok(len(READBACK_STEPS) >= 5, "post-restart readback steps present")
    ok(all(s["method"] in {"GET", "POST", "PUT", "DELETE"} for s in STEPS), "valid methods")
    ok(all(s["path"].startswith(("/v3/", "/registry/")) for s in STEPS + READBACK_STEPS),
       "AI API paths")
    ok(all(s.get("surface") == "registry" for s in STEPS if s["group"] == "wellknown"),
       "well-known steps routed to registry surface")
    ok(all(AB_PREFIX in json.dumps(s.get("form", {})) or AB_PREFIX in json.dumps(s.get("query", {}))
           or s.get("filter_name") or s.get("observation_only") or s.get("files")
           or AB_PREFIX in s["path"] or "@from:" in json.dumps(s.get("form", {}))
           or "@from:" in json.dumps(s.get("query", {}))
           or s["group"] == "import" for s in STEPS + READBACK_STEPS + OBSERVATION_STEPS),
       "all steps scoped to AB_PREFIX or import/observation")
    ok(encode_form({"a": "1", "b": "two words"}) == b"a=1&b=two+words", "form encoding")
    body, ct = encode_multipart({"namespaceId": "public"}, {"file": ("x.zip", b"PK\x03\x04")})
    ok(ct.startswith("multipart/form-data; boundary=")
       and b'name="namespaceId"' in body and b'filename="x.zip"' in body, "multipart encoding")
    ok(build_url("http://x:8848/", "/v3/console/ai/skills", {"a": "1"})
       == "http://x:8848/v3/console/ai/skills?a=1", "url building")
    parsed, text = parse_body(b'{"code":0,"data":"1.0.0"}', "application/json")
    ok(parsed == {"code": 0, "data": "1.0.0"} and text is None, "json parse")
    parsed, text = parse_body(b"plain text", "text/plain")
    ok(parsed is None and text == "plain text", "text parse")
    parsed, text = parse_body(SKILL_SINGLE_ZIP, "application/zip")
    ok(isinstance(parsed, dict) and "__zip_entries__" in parsed
       and "SKILL.md" in parsed["__zip_entries__"]
       and "scripts/run.sh" in parsed["__zip_entries__"], "canonical zip digest")
    prior = {"skill_draft_create": {"body_json": {"code": 0, "data": "1.0.0"}},
             "search": {"body_json": {"data": {"items": [{"externalId": "x"}]}}}}
    ok(resolve_value("@from:skill_draft_create", prior) == "1.0.0", "version reference")
    ok(resolve_value("@from:missing_step", prior) == "1.0.0", "version fallback")
    ok(resolve_value("1.0.0", prior) == "1.0.0", "literal value")
    ok(resolve_value("@from_json:search:data.items", prior) == '[{"externalId":"x"}]',
       "json path reference")
    os.environ["NACOS_PATH_PREFIX"] = "/nacos"
    os.environ["NACOS_ADMIN_PREFIX"] = "/nacos"
    os.environ["NACOS_REGISTRY_PREFIX"] = "/nacos"
    try:
        ok(build_url("http://x:8848", "/v3/console/ai/skills", None)
           == "http://x:8848/nacos/v3/console/ai/skills", "context path prefix")
        ok(build_url("http://x:8848", "/registry/public/.well-known/skills/index.json",
                     None, "admin") == "http://x:8848/nacos/registry/public/.well-known/skills/index.json",
           "registry under context path")
    finally:
        os.environ.pop("NACOS_PATH_PREFIX", None)
        os.environ.pop("NACOS_ADMIN_PREFIX", None)
        os.environ.pop("NACOS_REGISTRY_PREFIX", None)
    resolved = resolve_step(
        {"id": "x", "group": "g", "method": "POST", "path": "/p", "form": {"version": "@from:skill_draft_create"}},
        prior,
    )
    ok(resolved["form"]["version"] == "1.0.0", "step resolution")
    ok(json.loads(SKILL_CARD)["name"] == SKILL_NAME, "skill fixture name")
    ok(json.loads(AGENT_SPEC_CARD)["name"] == AGENT_SPEC_NAME, "agentspec fixture name")
    ok(json.loads(AGENT_CARD)["name"] == AGENT_NAME, "a2a fixture name")
    spec_manifest = json.loads(
        zipfile.ZipFile(io.BytesIO(AGENTSPEC_SINGLE_ZIP)).read("manifest.json")
    )
    ok(spec_manifest["worker"]["suggested_name"] == ZIP_SPEC_NAME, "agentspec zip fixture")
    ok(UPSTREAM_COMMIT.startswith("0663cd1e"), "upstream pin")
    os.environ["AI_DIFF_IMPORT_STUB"] = "0"
    try:
        ok(all(s["group"] != "import" for s in _active_steps()), "import steps skipped without stub")
    finally:
        os.environ.pop("AI_DIFF_IMPORT_STUB", None)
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
    if len(argv) == 4 and argv[1] == "--readback":
        run(argv[2], Path(argv[3]), READBACK_STEPS)
        return 0
    if len(argv) == 3:
        run(argv[1], Path(argv[2]))
        return 0
    print(__doc__, file=sys.stderr)
    return 2


if __name__ == "__main__":
    raise SystemExit(main(sys.argv))
