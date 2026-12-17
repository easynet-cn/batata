#!/usr/bin/env bash
# Advisory Apollo wire A/B: the unmodified Java suite drives both sides through
# the same recording proxy. Always exits 0.
set -uo pipefail

RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"
HARNESS="$ROOT/compat/apollo/sdk-diff"
REPORT_DIR="$ROOT/reports/compat-apollo-sdk-diff/$RUN_ID"
DATA_DIR="$ROOT/data/compat-apollo-sdk-diff/$RUN_ID"
mkdir -p "$REPORT_DIR" "$DATA_DIR"

{
  echo "run=$RUN_ID"
  echo "note=advisory only; verdicts do not affect any gate"
  echo "--- images ---"
  echo "upstream_config=$(podman image inspect docker.io/apolloconfig/apollo-configservice:3.1.0 --format '{{.Id}}' 2>/dev/null)"
  echo "batata=$(podman image inspect batata-compat:local --format '{{.Id}}' 2>/dev/null)"
} > "$REPORT_DIR/summary.txt"

PORT_BASE=19230
run_side() {
  local side="$1" combo="$2" port="$3"
  local work="$DATA_DIR/auth-off-$side"
  local result="$work/results"
  local captures="$work/captures"
  mkdir -p "$result" "$captures"
  python3 "$HARNESS/scripts/gen_compose.py" "$combo" "$work/compose.yml" || return 0

  local project="apolloab-wire-$side-$RUN_ID"
  echo "--- $side (project=$project port=$port) ---"
  COMPOSE_PROJECT_NAME="$project" APOLLO_PORT="$port" RESULT_DIR="$result" \
    CAPTURE_DIR="$captures" \
    PORTAL_ENV_CONFIG="$work/config/apollo-env.properties" \
    podman compose -p "$project" -f "$work/compose.yml" up -d proxy \
    > "$work/compose.log" 2>&1
  echo "$?" > "$work/compose.rc"
  COMPOSE_PROJECT_NAME="$project" APOLLO_PORT="$port" RESULT_DIR="$result" \
    CAPTURE_DIR="$captures" \
    PORTAL_ENV_CONFIG="$work/config/apollo-env.properties" \
    podman compose -p "$project" -f "$work/compose.yml" run --rm sdk-runner \
    > "$work/runner.log" 2>&1
  echo "$?" > "$work/runner.rc"
  cp -f "$result/suite.log" "$work/suite.log" 2>/dev/null
  cp -f "$result/suite.rc" "$work/suite.rc" 2>/dev/null
  echo "${side}_suite_rc=$(cat "$work/suite.rc" 2>/dev/null || echo missing)" >> "$REPORT_DIR/summary.txt"
  echo "${side}_capture_records=$(wc -l < "$captures/apollo-http.jsonl" 2>/dev/null || echo 0)" >> "$REPORT_DIR/summary.txt"
  COMPOSE_PROJECT_NAME="$project" podman compose -p "$project" -f "$work/compose.yml" down -v \
    >> "$REPORT_DIR/summary.txt" 2>&1 || true
}

mkdir -p "$REPORT_DIR/auth-off/baseline" "$REPORT_DIR/auth-off/batata"
run_side baseline baseline "$PORT_BASE"
run_side batata batata "$((PORT_BASE+1))"
cp -rf "$DATA_DIR/auth-off-baseline/captures" "$REPORT_DIR/auth-off/baseline/" 2>/dev/null
cp -rf "$DATA_DIR/auth-off-batata/captures" "$REPORT_DIR/auth-off/batata/" 2>/dev/null

python3 "$HARNESS/scripts/analyze.py" "$REPORT_DIR" >> "$REPORT_DIR/summary.txt" 2>&1
echo "report: $REPORT_DIR/summary.txt"
exit 0
