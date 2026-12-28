#!/usr/bin/env python3
"""Validate docs/compat inventories (batata compatibility tracking).

Checks:
  1. feature-ID format           F-<PROTO>-<MODULE>-<NNN>  (PROTO: NAC|CON|APO|SYS)
  2. global uniqueness of every feature ID across all inventories
  3. per (PROTO, MODULE) contiguous numbering 1..N with no gaps/duplicates
  4. every feature row carries a valid Status enum cell; the status is read
     from that cell, so status markers quoted inside notes cannot reclassify it
  5. each features.md Summary **Total** row matches recomputed rows/status/rate,
     and the per-module Summary rows add up to that Total row
  6. README global summary matches recomputed features + T-ID data-row counts
  7. 🟢 rows in anchor-bearing inventories carry a resolvable crate anchor
  8. F-ID references anywhere under docs/compat resolve to a known feature
  9. backticked file links in README resolve to an existing path
 10. the declared Nacos alignment target matches every executable/config
     version declaration (Java SDK pom, server compat version, inventory headings)
 11. README layout F-ID counts match the recomputed per-inventory row counts
 12. 🟢 rows with explicit `vN/...` paths in anchor-bearing inventories map
     to a real Actix route (scope + handler), not just an existing crate

Rationale: the old checker only validated ID syntax and one number in the
Summary row, so hand-maintained inventories could drift (false 🟢 rows, stale
global totals, dead links) while the gate stayed green. Check 10 prevents the
3.2.4 / 3.3.0-SNAPSHOT / 3.3.0-RC baseline split from coming back.

Usage: scripts/compat_check.py [features.md ...]   (default: every features.md under docs/compat)
Exit code 0 = ok, 1 = at least one problem.
"""
from __future__ import annotations

import re
import sys
from collections import Counter, defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
COMPAT = ROOT / "docs" / "compat"
README = COMPAT / "README.md"
PROTOS = ("NAC", "CON", "APO", "SYS")
PROTO_NAMES = {"nacos": "Nacos", "consul": "Consul", "apollo": "Apollo"}
STATUS = ("🟢", "🟡", "⚡", "⚪", "⛔")  # ordered: deterministic status detection
STATUS_SET = set(STATUS)

ID_RE = re.compile(r"F-(NAC|CON|APO|SYS)-([A-Z][A-Z-]*[A-Z])-(\d+)")
ROW_RE = re.compile(r"^\|\s*F-(?:NAC|CON|APO|SYS)-[A-Z][A-Z-]*[A-Z]-\d+\s*\|")
TROW_RE = re.compile(r"^\|\s*T-(?:NAC|CON|APO|SYS)-")
FID_REF_RE = re.compile(r"\bF-(?:NAC|CON|APO|SYS)-[A-Z][A-Z-]*[A-Z]-\d+\b")
CRATE_RE = re.compile(r"\bbatata-[a-z0-9-]+\b")
EXPLICIT_PATH_RE = re.compile(r"`(/?v[0-9]/[a-zA-Z0-9_/{}$.?=&-]+)`")
ROUTE_ATTR_RE = re.compile(r'#\[(?:get|post|put|delete|patch)\(\s*"([^"]*)"')
ROUTE_CALL_RE = re.compile(r'\.route\(\s*"([^"]*)"')
RESOURCE_RE = re.compile(r'web::resource\(\s*"([^"]*)"')
SCOPE_RE = re.compile(r'web::scope\(\s*"([^"]*)"')
ROUTES_WITH_RE = re.compile(r'routes_with\([^,]+,\s*"([^"]+)"')
TOTAL_RE = re.compile(r"^\|\s*\*\*Total\*\*\s*\|")
GS_ROW_RE = re.compile(r"^\|\s*(Nacos|Consul|Apollo|\*\*Total\*\*)\s*\|")
PATH_REF_RE = re.compile(r"`((?:docs/compat|scripts|reports|crates|sdk-tests)/[^`]+)`")
TARGET_RE = re.compile(r"Alignment target: Nacos (\d+\.\d+\.\d+) GA")
LAYOUT_FIDS_RE = re.compile(r"\b(\d+) F-IDs\b")
# (relative path, regex capturing the declared version, whether the file is required)
VERSION_DECLARATIONS = (
    (
        "sdk-tests/nacos-java-tests/pom.xml",
        re.compile(r"<nacos\.version>\s*(\d+\.\d+\.\d+)\s*</nacos\.version>"),
        True,
    ),
    (
        "conf/application.yml",
        re.compile(r"^nacos\.version:\s*(\d+\.\d+\.\d+)\s*$", re.M),
        True,
    ),
    (
        "deploy/k8s/configmap.yaml",
        re.compile(r"^[ \t]*nacos\.version:\s*(\d+\.\d+\.\d+)\s*$", re.M),
        True,
    ),
    (
        "docs/compat/nacos/features.md",
        re.compile(r"Upstream baseline: \*\*Nacos (\d+\.\d+\.\d+) GA"),
        True,
    ),
    (
        "docs/compat/nacos/tests.md",
        re.compile(r"Upstream baseline: \*\*Nacos (\d+\.\d+\.\d+) GA"),
        True,
    ),
    (
        "docs/compat/review-report.md",
        re.compile(r"align with Nacos (\d+\.\d+\.\d+) GA"),
        True,
    ),
)


def cells(line: str) -> list[str]:
    return [c.strip() for c in line.strip().strip("|").split("|")]


def row_status(line: str) -> str | None:
    # Status emoji lives in different column positions across tables, so scan
    # the cells rather than the whole line. A cell may carry a suffix such as
    # `🟢 [D]`; notes may quote other markers and must not reclassify the row.
    for cell in cells(line):
        head = cell.split(maxsplit=1)[0] if cell else ""
        if head in STATUS_SET:
            return head
    return None


def number(cell: str) -> int | None:
    return int(re.sub(r"[^0-9]", "", cell)) if re.search(r"\d", cell) else None


def pct(green: int, total: int) -> int:
    return int(100 * green / total + 0.5) if total else 0


def crate_anchored(line: str) -> bool:
    """A row is anchored when it names at least one existing crate under crates/."""
    return any((ROOT / "crates" / name).is_dir() for name in set(CRATE_RE.findall(line)))


def load_route_index() -> dict[str, set[str]]:
    """Index Actix scopes and routes declared under crates/ (excluding tests).

    A `scope` is only paired with routes from the same crate: combining an
    unrelated crate's scope with another crate's handler used to manufacture
    false positives (e.g. consul's `/leave` under a phantom `server` scope).
    """
    crate_routes: dict[str, set[str]] = defaultdict(set)
    crate_scopes: dict[str, set[str]] = defaultdict(set)
    all_routes: set[str] = set()
    all_scopes: set[str] = set()
    local_pairs: set[str] = set()

    for path in sorted((ROOT / "crates").rglob("*.rs")):
        if "tests" in path.parts:
            continue
        src = path.read_text(errors="ignore").split("#[cfg(test)]")[0]
        crate = path.relative_to(ROOT / "crates").parts[0]
        routes = {
            m.strip("/")
            for rx in (ROUTE_ATTR_RE, RESOURCE_RE, ROUTE_CALL_RE)
            for m in rx.findall(src)
        }
        scopes = {
            m.strip("/")
            for rx in (SCOPE_RE, ROUTES_WITH_RE)
            for m in rx.findall(src)
        }
        crate_routes[crate].update(routes)
        crate_scopes[crate].update(scopes)
        all_routes.update(routes)
        all_scopes.update(scopes)
        for route in routes:
            for scope in scopes:
                if scope:
                    local_pairs.add(f"{scope}/{route}")

    combos: set[str] = set()
    for crate, scopes in crate_scopes.items():
        for scope in scopes:
            for route in crate_routes[crate]:
                if scope:
                    combos.add(f"{scope}/{route}")

    return {
        "local_pairs": local_pairs,
        "combos": combos,
        "routes": all_routes,
        "scopes": all_scopes,
    }


def explicit_paths(line: str) -> list[str]:
    """Return concrete `vN/...` paths in a row, skipping abbreviated templates."""
    paths: list[str] = []
    for raw in EXPLICIT_PATH_RE.findall(line):
        path = raw.split("?")[0].strip("/")
        if "..." in path or "${" in path:
            continue
        paths.append(path)
    return paths


def route_anchored(path: str, index: dict[str, set[str]]) -> bool:
    """Check whether a concrete path maps to a declared scope + handler."""
    segments = path.strip("/").split("/")
    for span in (3, 2):
        if span <= len(segments) and "/".join(segments[-span:]) in index["local_pairs"]:
            return True
    for combo in index["combos"]:
        if path.endswith(combo) or f"/{path}".endswith(f"/{combo}"):
            return True
    # A collection root declared as a scope with an empty-route handler.
    if "" in index["routes"] and any(
        scope == segments[-1] or scope.endswith(f"/{segments[-1]}")
        for scope in index["scopes"]
    ):
        return True
    return False


def self_test_route_index(index: dict[str, set[str]]) -> list[str]:
    """Assert the route anchor checker detects a real missing console route."""
    problems: list[str] = []
    missing = "v3/console/core/cluster/server/leave"
    existing = "v3/console/core/cluster/nodes"
    synthetic = "v3/console/core/cluster/never_exists"
    if route_anchored(missing, index):
        problems.append("route anchor self-test: missing route unexpectedly matched")
    if not route_anchored(existing, index):
        problems.append("route anchor self-test: existing route unexpectedly missing")
    if route_anchored(synthetic, index):
        problems.append("route anchor self-test: synthetic route unexpectedly matched")
    return problems


def check_baseline_versions(problems: list[str]) -> str | None:
    """Check 10: every executable/heading version must equal the declared target.

    The README paragraph is the single source of truth. This catches the
    historical split where the E2E pom said 3.2.4, the server config said
    3.2.3 and the inventory headings said 3.3.0-SNAPSHOT / 3.3.0-RC.
    """
    if not README.exists():
        return None
    target_match = TARGET_RE.search(README.read_text())
    if not target_match:
        problems.append(
            f"{README.relative_to(ROOT)}: missing 'Alignment target: Nacos X.Y.Z GA' declaration"
        )
        return None
    target = target_match.group(1)
    for rel, pattern, required in VERSION_DECLARATIONS:
        path = ROOT / rel
        if not path.exists():
            if required:
                problems.append(f"baseline version: missing declaration file {rel}")
            continue
        m = pattern.search(path.read_text())
        if not m:
            problems.append(f"baseline version: no version declaration found in {rel}")
        elif m.group(1) != target:
            problems.append(
                f"baseline version: {rel} declares {m.group(1)}, alignment target is {target}"
            )
    return target


def main(argv: list[str]) -> int:
    feature_files = [Path(a) for a in argv] if argv else sorted(COMPAT.rglob("features.md"))
    problems: list[str] = []
    seen: dict[str, str] = {}
    per_module: dict[tuple[str, str], set[int]] = defaultdict(set)
    counts: Counter[str] = Counter()
    tallies: dict[str, tuple[int, Counter[str]]] = {}
    anchor_notes: list[str] = []
    declared_target: str | None = None
    route_index = load_route_index()
    checked_routes = 0
    problems.extend(self_test_route_index(route_index))

    for f in feature_files:
        if not f.exists():
            problems.append(f"{f}: file not found")
            continue
        label = str(f.relative_to(ROOT)) if f.is_relative_to(ROOT) else str(f)
        try:
            lines = f.read_text().splitlines()
        except OSError as e:
            problems.append(f"{f}: {e}")
            continue

        rows = 0
        tally: Counter[str] = Counter()
        green = 0
        green_anchored = 0
        missing_anchors: list[str] = []
        missing_routes: list[str] = []

        for ln, line in enumerate(lines, 1):
            if not ROW_RE.match(line):
                continue
            rows += 1
            m = ID_RE.search(line)
            assert m, line
            fid = m.group(0)
            proto, mod, num = m.group(1), m.group(2), int(m.group(3))

            if fid in seen:
                problems.append(f"{label}:{ln}: duplicate feature id {fid} (also in {seen[fid]})")
            else:
                seen[fid] = label
            per_module[(proto, mod)].add(num)

            st = row_status(line)
            if st not in STATUS_SET:
                problems.append(f"{label}:{ln}: {fid} invalid status cell {st!r}")
                continue
            tally[st] += 1
            if st == "🟢":
                green += 1
                if crate_anchored(line):
                    green_anchored += 1
                else:
                    missing_anchors.append(f"{fid}@{ln}")
                for path in explicit_paths(line):
                    checked_routes += 1
                    if not route_anchored(path, route_index):
                        missing_routes.append(f"{fid}@{ln} {path}")

        counts[label] = rows
        tallies[f.parent.name] = (rows, tally)

        # Check 7: only enforce anchors in inventories that actually maintain them.
        # Nacos fills `batata impl` for every 🟢 row; Consul/Apollo leave it empty
        # by convention, so requiring it there would produce ~350 false positives.
        if green and green_anchored / green >= 0.8:
            if missing_anchors:
                problems.append(
                    f"{label}: {len(missing_anchors)} 🟢 row(s) without a resolvable crate anchor: "
                    + ", ".join(missing_anchors[:8])
                )
            anchor_notes.append(f"{f.parent.name} {green_anchored}/{green} anchored")
        else:
            anchor_notes.append(f"{f.parent.name} anchors not maintained (skipped)")

        # Check 12: explicit paths in 🟢 rows must map to a real Actix route,
        # not merely to a crate directory (crate_anchored only checked the latter).
        if green and green_anchored / green >= 0.8 and missing_routes:
            problems.append(
                f"{label}: {len(missing_routes)} 🟢 row(s) claim missing route(s): "
                + ", ".join(missing_routes[:8])
            )

        # Check 5: Summary **Total** row must match the recomputed values.
        total_lines = [(ln, line) for ln, line in enumerate(lines, 1) if TOTAL_RE.match(line)]
        if not total_lines:
            problems.append(f"{label}: missing Summary **Total** row")
        else:
            ln, line = total_lines[-1]
            c = cells(line)
            if len(c) < 8:
                problems.append(f"{label}:{ln}: Summary **Total** row has too few cells")
            else:
                got = [number(x) for x in c[1:7]]
                expected = [tally[s] for s in STATUS] + [rows]
                if got != expected:
                    problems.append(
                        f"{label}:{ln}: Summary statuses/total {got} != recomputed {expected}"
                    )
                rate = number(c[7])
                if rate != pct(tally["🟢"], rows):
                    problems.append(
                        f"{label}:{ln}: Summary impl rate {rate}% != "
                        f"{pct(tally['🟢'], rows)}%"
                    )

        # Check 5b: the per-module Summary rows must add up to the Total row.
        # Check 5 recomputes only the Total row from F-ID rows, so a single
        # stale module row used to stay green as long as the Total was right.
        summary_start = next(
            (i for i, line in enumerate(lines) if line.startswith("# Summary")), None
        )
        if summary_start is not None and total_lines:
            ln, total_line = total_lines[-1]
            expected_total = [number(x) for x in cells(total_line)[1:7]]
            component_total = [0] * 6
            component_rows = 0
            for line in lines[summary_start:]:
                if not line.startswith("|") or TOTAL_RE.match(line):
                    continue
                c = cells(line)
                if len(c) < 8:
                    continue
                values = [number(x) for x in c[1:7]]
                if any(v is None for v in values):
                    continue  # header or separator row
                component_total = [a + b for a, b in zip(component_total, values)]
                component_rows += 1
            if component_rows and component_total != expected_total:
                problems.append(
                    f"{label}:{ln}: Summary module rows sum to {component_total} "
                    f"!= Total row {expected_total}"
                )

    # Check 3: contiguity.
    for (proto, mod), nums in sorted(per_module.items()):
        n = len(nums)
        if nums != set(range(1, n + 1)):
            missing = sorted(set(range(1, max(nums) + 1)) - nums)
            problems.append(f"module {proto}-{mod}: {n} ids, max {max(nums)}, missing {missing}")

    # Known feature ids from *all* inventories, independent of argv.
    known_ids: set[str] = set()
    for f in sorted(COMPAT.rglob("features.md")):
        for line in f.read_text().splitlines():
            if ROW_RE.match(line):
                m = ID_RE.search(line)
                if m:
                    known_ids.add(m.group(0))

    # Check 8: every F-... reference must resolve to a registered feature.
    for f in sorted(COMPAT.rglob("*.md")):
        label = str(f.relative_to(ROOT))
        for ln, line in enumerate(f.read_text().splitlines(), 1):
            for ref in FID_REF_RE.findall(line):
                if ref not in known_ids:
                    problems.append(f"{label}:{ln}: dangling F-ID reference {ref}")

    # Check 6: README global summary.
    if README.exists():
        readme_lines = README.read_text().splitlines()
        expected: dict[str, list[int]] = {}
        for proto, name in PROTO_NAMES.items():
            rows, tally = tallies.get(proto, (0, Counter()))
            tests_md = COMPAT / proto / "tests.md"
            t_rows = (
                sum(1 for line in tests_md.read_text().splitlines() if TROW_RE.match(line))
                if tests_md.exists()
                else 0
            )
            expected[name.lower()] = (
                [rows] + [tally[s] for s in STATUS] + [pct(tally["🟢"], rows), t_rows]
            )
        if expected:
            # v = [features, 5 status counts, impl rate, T-ID rows]
            totals = [sum(v[i] for v in expected.values()) for i in range(8)]
            expected["total"] = totals[:6] + [pct(totals[1], totals[0]), totals[7]]

        found: set[str] = set()
        for ln, line in enumerate(readme_lines, 1):
            m = GS_ROW_RE.match(line)
            if not m:
                continue
            key = m.group(1).strip("*").lower()
            if key not in expected:
                continue
            found.add(key)
            c = cells(line)
            if len(c) < 9:
                problems.append(f"{README.relative_to(ROOT)}:{ln}: global summary row has too few cells")
                continue
            got = [number(x) for x in c[1:9]]
            if got != expected[key]:
                problems.append(
                    f"{README.relative_to(ROOT)}:{ln}: global summary {key} {got} "
                    f"!= recomputed {expected[key]}"
                )
        for key in expected:
            if key not in found:
                problems.append(f"{README.relative_to(ROOT)}: missing global summary row for {key}")

        # Check 11: the hand-written layout block must not keep stale F-ID
        # counts (it is prose, so checks 5/6 never see it). Only enforce when
        # all inventories were passed, i.e. the default full-inventory run.
        if len(tallies) == len(PROTO_NAMES):
            layout_counts = sorted(int(x) for x in LAYOUT_FIDS_RE.findall(README.read_text()))
            expected_counts = sorted(rows for rows, _ in tallies.values())
            if layout_counts != expected_counts:
                problems.append(
                    f"{README.relative_to(ROOT)}: layout F-ID counts {layout_counts} "
                    f"!= recomputed inventories {expected_counts}"
                )

        # Check 10: one declared alignment target across pom/config/headings.
        declared_target = check_baseline_versions(problems)

        # Check 9: backticked file links must resolve (placeholders and commands excluded).
        for ln, line in enumerate(readme_lines, 1):
            for m in PATH_REF_RE.finditer(line):
                raw = m.group(1)
                token = raw.split()[0] if raw.split() else raw
                token = re.sub(r":\d+(?:-\d+)?$", "", token)  # strip :line suffix
                if any(ch in token for ch in "<>{}"):
                    continue  # placeholder such as <timestamp>
                if "*" in token:
                    if not list(ROOT.glob(token)):
                        problems.append(f"{README.relative_to(ROOT)}:{ln}: dead path glob {token}")
                elif not (ROOT / token).exists():
                    problems.append(f"{README.relative_to(ROOT)}:{ln}: dead path link {token}")
    else:
        problems.append(f"{README}: file not found")

    if problems:
        for p in problems:
            print(f"  ✗ {p}", file=sys.stderr)
        print(f"\n{len(problems)} problem(s).", file=sys.stderr)
        return 1

    total_features = sum(counts.values())
    total_tests = sum(
        sum(1 for line in (COMPAT / proto / "tests.md").read_text().splitlines() if TROW_RE.match(line))
        for proto in PROTO_NAMES
        if (COMPAT / proto / "tests.md").exists()
    )
    print(
        f"OK: {len(counts)} inventory file(s), {total_features} feature rows, "
        f"{total_tests} T-ID rows; summaries, anchors and references consistent."
    )
    print("  anchor coverage: " + "; ".join(anchor_notes))
    print(f"  route anchors checked: {checked_routes} explicit path(s)")
    print(f"  Nacos alignment target: {declared_target or '?'} GA (pom/config/headings agree)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
