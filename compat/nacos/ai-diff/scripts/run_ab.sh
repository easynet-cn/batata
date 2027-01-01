#!/usr/bin/env bash
# Run deterministic AI business scenarios across five surfaces against upstream
# Nacos 3.3.2 and batata through recording HTTP proxies, then produce an offline
# behaviour + response + filtered state-delta + post-restart readback diff.
#
# Everything is advisory: verdicts never fail a build gate; exit code is 0.
#
# Usage: run_ab.sh [run_id]
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/nacos/ai-diff"
SCRIPTS="$ASSETS/scripts"
RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"

DATA_ROOT="$REPO/data/compat-ai-diff/$RUN_ID"
REPORT_ROOT="$REPO/reports/compat-ai-diff/$RUN_ID"
mkdir -p "$DATA_ROOT" "$REPORT_ROOT"

STUB_PORT=19190
STUB_PID=""
cleanup() {
  if [[ -n "$STUB_PID" ]]; then kill "$STUB_PID" >/dev/null 2>&1 || true; fi
}
trap cleanup EXIT

echo "=== ai-diff A/B run=${RUN_ID} ==="
echo "data_root=${DATA_ROOT}"
echo "report_root=${REPORT_ROOT}"

echo "[stub] starting hermetic MCP Registry stub on 127.0.0.1:${STUB_PORT} ..."
python3 "$SCRIPTS/import_stub.py" --port "$STUB_PORT" >"$DATA_ROOT/import-stub.log" 2>&1 &
STUB_PID=$!
export AI_DIFF_IMPORT_STUB=1
export AI_DIFF_IMPORT_STUB_URL="http://host.containers.internal:${STUB_PORT}/v0/servers"

run_side() {
  local combo="$1"
  local work="$DATA_ROOT/$combo"
  local report="$REPORT_ROOT/$combo"
  mkdir -p "$work" "$report/captures/admin" "$report/captures/registry"

  AI_DIFF_IMPORT_STUB_URL="$AI_DIFF_IMPORT_STUB_URL" \
    python3 "$SCRIPTS/gen_compose.py" "$combo" "$work/compose.yml" || return 1

  local proxy_port state_port path_prefix admin_prefix registry_prefix registry_direct console_direct="" admin_proxy_port registry_api_port
  case "$combo" in
    # Upstream serves console AI on its separate 8080 listener at '/',
    # and admin/client/registry on 8848 under '/nacos'.
    baseline)
      proxy_port=18958; admin_proxy_port=18968; registry_api_port=18978; state_port=19058
      path_prefix=""; admin_prefix="/nacos"; registry_prefix=""
      registry_direct=19048; console_direct=19058 ;;
    # Batata serves console/admin/registry on 8848 under '/nacos'.
    batata)
      proxy_port=18959; admin_proxy_port=18969; registry_api_port=18979; state_port=19059
      path_prefix="/nacos"; admin_prefix="/nacos"; registry_prefix="/nacos"
      registry_direct=19059 ;;
  esac

  cat > "$work/compose.env" <<EOF
CAPTURE_DIR=${report}/captures
REGISTRY_PORT=${proxy_port}
ADMIN_PROXY_PORT=${admin_proxy_port}
REGISTRY_API_PORT=${registry_api_port}
REGISTRY_DIRECT_PORT=${registry_direct}
CONSOLE_DIRECT_PORT=${console_direct:-19058}
COMPOSE_PROJECT_NAME=aidiff-${combo}-${RUN_ID}
EOF

  local -a compose=(podman compose --env-file "$work/compose.env" -f "$work/compose.yml")
  down() { "${compose[@]}" down --remove-orphans -v >/dev/null 2>&1 || true; }

  down
  echo "[$combo] starting registry + recording proxies ..."
  "${compose[@]}" up -d nacos compat-proxy compat-proxy-admin compat-proxy-registry 2>>"$work/up.log" || {
    echo "[$combo] START FAILED"; tail -40 "$work/up.log"; down; return 1; }
  "${compose[@]}" up -d --wait nacos compat-proxy compat-proxy-admin compat-proxy-registry 2>>"$work/wait.log" || {
    echo "[$combo] NOT HEALTHY"; tail -40 "$work/wait.log"; down; return 1; }
  sleep 5

  echo "[$combo] running AI business scenarios (console prefix=${path_prefix:-/}, admin prefix=${admin_prefix:-/}) ..."
  NACOS_PATH_PREFIX="$path_prefix" \
  NACOS_ADMIN_PREFIX="$admin_prefix" \
  AI_DIFF_CONSOLE_URL="http://127.0.0.1:${proxy_port}" \
  AI_DIFF_ADMIN_URL="http://127.0.0.1:${admin_proxy_port}" \
  AI_DIFF_REGISTRY_URL="http://127.0.0.1:${registry_api_port}" \
  NACOS_REGISTRY_PREFIX="$registry_prefix" \
    python3 "$SCRIPTS/scenarios.py" \
    "http://127.0.0.1:${proxy_port}" \
    "$report/results.jsonl" 2>&1 | tee "$report/scenario.log"
  sleep 2

  echo "[$combo] capturing filtered AI state (direct) ..."
  NACOS_PATH_PREFIX="$path_prefix" NACOS_ADMIN_PREFIX="$admin_prefix" \
  NACOS_REGISTRY_PREFIX="$registry_prefix" \
    python3 "$SCRIPTS/scenarios.py" \
    --snapshot "http://127.0.0.1:${state_port}" \
    "$report/state.json" 2>&1 | tee "$report/state.log" || true

  echo "[$combo] restarting nacos to verify persistence ..."
  "${compose[@]}" restart nacos >/dev/null 2>&1
  "${compose[@]}" up -d --wait nacos 2>>"$work/wait-restart.log" || {
    echo "[$combo] RESTART NOT HEALTHY"; tail -40 "$work/wait-restart.log"; down; return 1; }
  sleep 5
  NACOS_PATH_PREFIX="$path_prefix" NACOS_ADMIN_PREFIX="$admin_prefix" \
  AI_DIFF_CONSOLE_URL="http://127.0.0.1:${proxy_port}" \
  AI_DIFF_ADMIN_URL="http://127.0.0.1:${admin_proxy_port}" \
  AI_DIFF_REGISTRY_URL="http://127.0.0.1:${registry_api_port}" \
  NACOS_REGISTRY_PREFIX="$registry_prefix" \
    python3 "$SCRIPTS/scenarios.py" --readback \
    "http://127.0.0.1:${proxy_port}" "$report/readback.jsonl" 2>&1 | tee "$report/readback.log" || true

  echo "[$combo] proxy captures:"
  wc -l "$report"/captures/*.jsonl "$report"/captures/admin/*.jsonl "$report"/captures/registry/*.jsonl 2>/dev/null || true
  down
  return 0
}

BASE_RC=0
BAT_RC=0
run_side baseline || BASE_RC=1
run_side batata || BAT_RC=1

echo "[analyze] baseline vs batata ..."
python3 "$SCRIPTS/analyze.py" "$REPORT_ROOT" | tee "$REPORT_ROOT/analyzer.txt"
ANALYZER_RC=${PIPESTATUS[0]}

{
  echo "run=${RUN_ID}"
  echo "baseline_rc=${BASE_RC}"
  echo "batata_rc=${BAT_RC}"
  echo "analyzer_rc=${ANALYZER_RC}"
  echo "note=advisory only; verdicts do not affect any gate"
  cat "$REPORT_ROOT/summary.txt" 2>/dev/null || true
} > "$REPORT_ROOT/summary-full.txt"

echo "=== done; report: $REPORT_ROOT/summary-full.txt ==="
exit 0
