#!/usr/bin/env python3
"""Hermetic local MCP Registry stub for the AI import pipeline A/B diff.

Upstream ships `mcp-registry-protocol` (disabled by default, blank endpoint)
and Batata mirrors it. Both are pointed at this stub via pinned configuration
overrides so `/v3/{admin,console}/ai/import/{search,validate,execute}` can be
exercised end to end without touching the public internet.

Usage:
    import_stub.py --self-test
    import_stub.py --port 19190            # serves GET /v0/servers
"""
from __future__ import annotations

import argparse
import http.server
import json
import sys

SERVER_NAME = "ab-compat-import-mcp"


def registry_page() -> dict:
    """Deterministic MCP Registry `/v0/servers` page scoped to AB_PREFIX."""
    return {
        "servers": [
            {
                "server": {
                    "name": SERVER_NAME,
                    "description": "A/B deterministic imported MCP server",
                    "version": "1.0.0",
                    "status": "active",
                    "repository": {
                        "url": "https://example.com/ab-compat-import-mcp",
                        "source": "github",
                    },
                    "remotes": [
                        {"type": "streamable-http", "url": "https://example.com/mcp"}
                    ],
                    "packages": [],
                },
                "meta": {
                    "official": {
                        "publishedAt": "2026-01-01T00:00:00Z",
                        "isLatest": True,
                        "status": "active",
                    }
                },
            }
        ],
        "metadata": {"nextCursor": None},
    }


def self_test() -> int:
    checks = 0

    def ok(cond: bool, label: str) -> None:
        nonlocal checks
        assert cond, label
        checks += 1

    page = registry_page()
    ok(len(page["servers"]) == 1, "one deterministic server")
    srv = page["servers"][0]["server"]
    ok(srv["name"] == SERVER_NAME and srv["name"].startswith("ab-compat-"),
       "fixture scoped to AB_PREFIX")
    ok(srv["version"] == "1.0.0" and srv["remotes"][0]["type"] == "streamable-http",
       "registry fields complete")
    ok(page["metadata"]["nextCursor"] is None, "single-page cursor")
    ok(json.dumps(page) == json.dumps(registry_page()), "deterministic serialization")
    print(f"SELF-TEST PASS: import stub ({checks} cases)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--port", type=int, default=19190)
    args = parser.parse_args(argv)
    if args.self_test:
        return self_test()

    payload = json.dumps(registry_page(), separators=(",", ":")).encode("utf-8")

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self) -> None:
            if self.path.split("?", 1)[0] != "/v0/servers":
                self.send_error(404)
                return
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(payload)))
            self.end_headers()
            self.wfile.write(payload)

        def log_message(self, fmt: str, *args: object) -> None:
            print("import-stub: " + (fmt % args), file=sys.stderr, flush=True)

    server = http.server.ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
    print(f"import-stub listening on 127.0.0.1:{args.port}/v0/servers", flush=True)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
