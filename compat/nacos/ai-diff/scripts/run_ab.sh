#!/usr/bin/env bash
# Run deterministic AI business scenarios against upstream Nacos 3.3.2 and
# batata through the existing sdk-diff recording HTTP proxy, then produce an
# offline behaviour + response + filtered state-delta diff.
#
# Everything is advisory: verdicts never fail a build gate; exit code is 0.
#
# Usage: run_ab.sh [run_id]
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/nacos/ai-diff"
SDK_DIFF="$REPO/compat/nacos/sdk-diff"
SCRIPTS="$ASSETS/scripts"
RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"

DATA_ROOT="$REPO/data/compat-ai-diff/$RUN_ID"
REPORT_ROOT="$REPO/reports/compat-ai-diff/$RUN_ID"
mkdir -p "$DATA_ROOT" "$REPORT_ROOT"

echo "=== ai-diff A/B run=${RUN_ID} ==="
echo "data_root=${DATA_ROOT}"
echo "report_root=${REPORT_ROOT}"

run_side() {
  local combo="$1"
  local work="$DATA_ROOT/$combo"
  local report="$REPORT_ROOT/$combo"
  mkdir -p "$work" "$report/captures"

  python3 "$SCRIPTS/gen_compose.py" "$combo" "$work/compose.yml" || return 1

  local proxy_port state_port path_prefix registry_direct console_direct=""
  case "$combo" in
    # Upstream serves console AI on its separate 8080 console JVM at '/'.
    baseline) proxy_port=18958; state_port=19058; path_prefix=""; registry_direct=19048; console_direct=19058 ;;
    # Batata serves console AI on 8848 under the /nacos context path.
    batata)   proxy_port=18959; state_port=19059; path_prefix="/nacos"; registry_direct=19059 ;;
  esac

  cat > "$work/compose.env" <<EOF
CAPTURE_DIR=${report}/captures
REGISTRY_PORT=${proxy_port}
REGISTRY_DIRECT_PORT=${registry_direct}
CONSOLE_DIRECT_PORT=${console_direct:-19058}
COMPOSE_PROJECT_NAME=aidiff-${combo}-${RUN_ID}
EOF

  local -a compose=(podman compose --env-file "$work/compose.env" -f "$work/compose.yml")
  down() { "${compose[@]}" down --remove-orphans -v >/dev/null 2>&1 || true; }

  down
  echo "[$combo] starting registry + recording proxy ..."
  "${compose[@]}" up -d nacos compat-proxy 2>>"$work/up.log" || {
    echo "[$combo] START FAILED"; tail -40 "$work/up.log"; down; return 1; }
  "${compose[@]}" up -d --wait nacos compat-proxy 2>>"$work/wait.log" || {
    echo "[$combo] NOT HEALTHY"; tail -40 "$work/wait.log"; down; return 1; }
  sleep 5

  echo "[$combo] running AI business scenarios via proxy (prefix=${path_prefix:-/}) ..."
  NACOS_PATH_PREFIX="$path_prefix" python3 "$SCRIPTS/scenarios.py" \
    "http://127.0.0.1:${proxy_port}" \
    "$report/results.jsonl" 2>&1 | tee "$report/scenario.log"
  sleep 2

  echo "[$combo] capturing filtered AI state (direct) ..."
  NACOS_PATH_PREFIX="$path_prefix" python3 "$SCRIPTS/scenarios.py" \
    --snapshot "http://127.0.0.1:${state_port}" \
    "$report/state.json" 2>&1 | tee "$report/state.log" || true

  echo "[$combo] proxy captures:"
  wc -l "$report"/captures/*.jsonl 2>/dev/null || true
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
