#!/usr/bin/env bash
# Run the curated SDK scenarios against upstream Nacos 3.3.x and batata,
# sequentially, each behind the recording proxy. Then run the offline
# analyzer. Everything is advisory: verdicts never fail a build gate.
#
# Usage: run_ab.sh [run_id]
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/nacos/sdk-diff"
SCRIPTS="$ASSETS/scripts"
RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"

DATA_ROOT="$REPO/data/compat-sdk-diff/$RUN_ID"
REPORT_ROOT="$REPO/reports/compat-sdk-diff/$RUN_ID"
mkdir -p "$DATA_ROOT" "$REPORT_ROOT"

echo "=== sdk-diff A/B run=${RUN_ID} ==="
echo "data_root=${DATA_ROOT}"
echo "report_root=${REPORT_ROOT}"

run_side() {
  local combo="$1"
  local work="$DATA_ROOT/$combo"
  local report="$REPORT_ROOT/$combo"
  mkdir -p "$work" "$report/captures"

  python3 "$SCRIPTS/gen_compose.py" "$combo" "$work/compose.yml" || return 1

  local reg_port state_port
  case "$combo" in
    baseline) reg_port=18948; state_port=19048 ;;
    batata)   reg_port=18949; state_port=19049 ;;
  esac

  cat > "$work/compose.env" <<EOF
CAPTURE_DIR=${report}/captures
REGISTRY_PORT=${reg_port}
REGISTRY_DIRECT_PORT=${state_port}
COMPOSE_PROJECT_NAME=sdkdiff-${combo}-${RUN_ID}
EOF

  local -a compose=(podman compose --env-file "$work/compose.env" -f "$work/compose.yml")
  down() { "${compose[@]}" down --remove-orphans -v >/dev/null 2>&1 || true; }

  down
  echo "[$combo] starting registry + proxy ..."
  "${compose[@]}" up -d nacos compat-proxy 2>>"$work/up.log" || {
    echo "[$combo] START FAILED"; tail -40 "$work/up.log"; down; return 1; }
  "${compose[@]}" up -d --wait nacos compat-proxy 2>>"$work/wait.log" || {
    echo "[$combo] NOT HEALTHY"; tail -40 "$work/wait.log"; down; return 1; }
  sleep 3

  echo "[$combo] running curated scenarios ..."
  "${compose[@]}" run --rm sdk-runner 2>&1 | tee "$report/scenario.log"
  local runner_rc=${PIPESTATUS[0]}
  echo "$runner_rc" > "$report/scenario.rc"

  # Let the proxy flush any in-flight gRPC records before teardown.
  sleep 2
  echo "[$combo] scenario exit=${runner_rc}; captures:"
  wc -l "$report"/captures/*.jsonl 2>/dev/null || true

  # Persisted terminal state: probe the registry directly (bypass proxy and
  # SDK cache), restart it, then probe again to prove the state survived.
  mkdir -p "$report/state"
  echo "[$combo] capturing persisted state (pre-restart) ..."
  python3 "$SCRIPTS/state_probe.py" "http://127.0.0.1:${state_port}" \
    "$report/state/pre.json" 2>&1 | tee "$report/state/probe-pre.log" || true
  "${compose[@]}" restart nacos >/dev/null 2>&1 || true
  echo "[$combo] capturing persisted state (post-restart) ..."
  python3 "$SCRIPTS/state_probe.py" "http://127.0.0.1:${state_port}" \
    "$report/state/post.json" --wait-seconds 90 2>&1 | tee "$report/state/probe-post.log" || true

  down
  return 0
}

BASE_RC=0
BAT_RC=0
run_side baseline || BASE_RC=1
run_side batata || BAT_RC=1

echo "[analyze] baseline vs batata (wire) ..."
python3 "$SCRIPTS/analyze.py" "$REPORT_ROOT" batata | tee "$REPORT_ROOT/analyzer.txt"
ANALYZER_RC=${PIPESTATUS[0]}

echo "[state-analyze] baseline vs batata (persisted terminal state) ..."
python3 "$SCRIPTS/state_diff.py" "$REPORT_ROOT" batata | tee "$REPORT_ROOT/state-analyzer.txt"
STATE_ANALYZER_RC=${PIPESTATUS[0]}

{
  echo "run=${RUN_ID}"
  echo "baseline_rc=${BASE_RC}"
  echo "batata_rc=${BAT_RC}"
  echo "analyzer_rc=${ANALYZER_RC}"
  echo "state_analyzer_rc=${STATE_ANALYZER_RC}"
  echo "note=advisory only; verdicts do not affect any gate"
  echo "--- baseline scenario ---"
  grep -E '^(SCENARIO|SUMMARY)' "$REPORT_ROOT/baseline/scenario.log" 2>/dev/null || true
  echo "--- batata scenario ---"
  grep -E '^(SCENARIO|SUMMARY)' "$REPORT_ROOT/batata/scenario.log" 2>/dev/null || true
  echo "--- analyzer ---"
  cat "$REPORT_ROOT/analyzer.txt" 2>/dev/null || true
  echo "--- state analyzer ---"
  cat "$REPORT_ROOT/state-analyzer.txt" 2>/dev/null || true
} > "$REPORT_ROOT/summary.txt"

echo "=== done; report: $REPORT_ROOT/summary.txt ==="
# Advisory: always succeed so this never blocks CI/gates.
exit 0
