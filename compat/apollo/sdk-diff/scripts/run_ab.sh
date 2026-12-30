#!/usr/bin/env bash
# Advisory Apollo wire + persisted-state A/B: the unmodified Java suite plus
# curated deterministic state scenarios drive both sides through the same dumb
# recording proxy against upstream Apollo 3.1.0 and batata. Persisted terminal
# state is then probed directly (pre/post restart) and diffed offline.
# Always exits 0; verdicts do not affect any gate.
#
# Usage: run_ab.sh [run_id]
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
  local side="$1" combo="$2" port="$3" config_port="$4" admin_port="$5"
  local work="$DATA_DIR/auth-off-$side"
  local result="$work/results"
  local captures="$work/captures"
  local state_dir="$REPORT_DIR/auth-off/$side/state"
  mkdir -p "$result" "$captures" "$state_dir"
  python3 "$HARNESS/scripts/gen_compose.py" "$combo" "$work/compose.yml" || return 0

  local project="apolloab-wire-$side-$RUN_ID"
  local -a env=(
    "COMPOSE_PROJECT_NAME=$project"
    "APOLLO_PORT=$port"
    "APOLLO_CONFIG_DIRECT_PORT=$config_port"
    "APOLLO_ADMIN_DIRECT_PORT=$admin_port"
    "RESULT_DIR=$result"
    "CAPTURE_DIR=$captures"
    "PORTAL_ENV_CONFIG=$work/config/apollo-env.properties"
  )
  local -a compose=(env "${env[@]}" podman compose -p "$project" -f "$work/compose.yml")
  local -a services=(batata proxy)
  local -a restart_services=(batata)
  if [ "$combo" = baseline ]; then
    services=(mysql config admin portal proxy)
    restart_services=(config admin portal)
  fi

  echo "--- $side (project=$project port=$port config_direct=$config_port admin_direct=$admin_port) ---"
  "${compose[@]}" up -d "${services[@]}" > "$work/compose.log" 2>&1
  echo "$?" > "$work/compose.rc"

  "${compose[@]}" run --rm sdk-runner > "$work/runner.log" 2>&1
  echo "$?" > "$work/runner.rc"
  cp -f "$result/suite.log" "$work/suite.log" 2>/dev/null
  cp -f "$result/suite.rc" "$work/suite.rc" 2>/dev/null
  echo "${side}_suite_rc=$(cat "$work/suite.rc" 2>/dev/null || echo missing)" >> "$REPORT_DIR/summary.txt"
  echo "${side}_capture_records=$(wc -l < "$captures/apollo-http.jsonl" 2>/dev/null || echo 0)" >> "$REPORT_DIR/summary.txt"

  echo "[$side] running curated state scenarios through proxy ..."
  python3 "$HARNESS/scripts/state_scenarios.py" "http://127.0.0.1:${port}" \
    "$state_dir/scenario.log" > "$state_dir/scenario-run.log" 2>&1
  echo "$?" > "$state_dir/scenario.rc"
  cp -f "$state_dir/scenario-run.log" "$state_dir/scenario.log" 2>/dev/null || true
  sleep 2
  wc -l "$captures"/apollo-http.jsonl 2>/dev/null || true

  # Persisted terminal state: probe directly (bypass proxy and SDK cache),
  # restart the registry, then probe again to prove persistence.
  echo "[$side] capturing persisted state (pre-restart) ..."
  python3 "$HARNESS/scripts/state_probe.py" \
    "http://127.0.0.1:${config_port}" "http://127.0.0.1:${admin_port}" \
    "$state_dir/pre.json" 2>&1 | tee "$state_dir/probe-pre.log" || true
  "${compose[@]}" restart "${restart_services[@]}" > "$state_dir/restart.log" 2>&1 || true
  echo "[$side] capturing persisted state (post-restart) ..."
  python3 "$HARNESS/scripts/state_probe.py" \
    "http://127.0.0.1:${config_port}" "http://127.0.0.1:${admin_port}" \
    "$state_dir/post.json" --wait-seconds 90 2>&1 | tee "$state_dir/probe-post.log" || true

  "${compose[@]}" down -v >> "$REPORT_DIR/summary.txt" 2>&1 || true
}

mkdir -p "$REPORT_DIR/auth-off/baseline" "$REPORT_DIR/auth-off/batata"
run_side baseline baseline "$PORT_BASE" "$((PORT_BASE+4))" "$((PORT_BASE+5))"
run_side batata   batata   "$((PORT_BASE+1))" "$((PORT_BASE+6))" "$((PORT_BASE+7))"
cp -rf "$DATA_DIR/auth-off-baseline/captures" "$REPORT_DIR/auth-off/baseline/" 2>/dev/null
cp -rf "$DATA_DIR/auth-off-batata/captures" "$REPORT_DIR/auth-off/batata/" 2>/dev/null

python3 "$HARNESS/scripts/analyze.py" "$REPORT_DIR" >> "$REPORT_DIR/summary.txt" 2>&1
python3 "$HARNESS/scripts/state_diff.py" "$REPORT_DIR" > "$REPORT_DIR/state-analyzer.txt" 2>&1
cat "$REPORT_DIR/state-analyzer.txt"

{
  echo "--- baseline curated state scenarios ---"
  grep -E '^(SCENARIO|SUMMARY)' "$REPORT_DIR/auth-off/baseline/state/scenario.log" 2>/dev/null || true
  echo "--- batata curated state scenarios ---"
  grep -E '^(SCENARIO|SUMMARY)' "$REPORT_DIR/auth-off/batata/state/scenario.log" 2>/dev/null || true
  echo "--- state analyzer ---"
  cat "$REPORT_DIR/state-analyzer.txt" 2>/dev/null || true
} >> "$REPORT_DIR/summary.txt"
echo "report: $REPORT_DIR/summary.txt"
exit 0
