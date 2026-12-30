#!/usr/bin/env bash
# Consul A/B: run the unmodified consul-go-tests plus curated deterministic
# state scenarios through the dumb recording proxy against upstream Consul
# 2.1.1 and batata under both ACL profiles, then capture persisted terminal
# state directly (pre/post restart) and diff wire + state offline.
# Advisory only: verdicts do not affect any gate; this script exits 0.
#
# Usage: run_ab.sh [run_id]
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
SCRIPTS="$REPO/compat/consul/sdk-diff/scripts"
RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"

DATA_ROOT="$REPO/data/compat-consul-sdk-diff/$RUN_ID"
REPORT_ROOT="$REPO/reports/compat-consul-sdk-diff/$RUN_ID"
mkdir -p "$DATA_ROOT" "$REPORT_ROOT"

echo "=== consul wire + state A/B run=${RUN_ID} ==="
echo "data_root=${DATA_ROOT}"
echo "report_root=${REPORT_ROOT}"

run_case() {
  local acl="$1" combo="$2"
  local work="$DATA_ROOT/$acl-$combo"
  local report="$REPORT_ROOT/$acl/$combo"
  local state_dir="$report/state"
  mkdir -p "$work" "$report/captures" "$report/results" "$state_dir"

  python3 "$SCRIPTS/gen_compose.py" "$combo" "$acl" "$work/compose.yml" || return 1
  local port direct_port
  case "$acl-$combo" in
    acl-off-baseline) port=19220; direct_port=19224 ;;
    acl-off-batata)   port=19221; direct_port=19225 ;;
    acl-on-baseline)  port=19222; direct_port=19226 ;;
    acl-on-batata)    port=19223; direct_port=19227 ;;
    *)                port=19230; direct_port=19234 ;;
  esac
  cat > "$work/compose.env" <<EOF
CAPTURE_DIR=${report}/captures
RESULT_DIR=${report}/results
CONSUL_PORT=${port}
REGISTRY_DIRECT_PORT=${direct_port}
COMPOSE_PROJECT_NAME=consdiff-${acl}-${combo}-${RUN_ID}
EOF

  local -a compose=(podman compose --env-file "$work/compose.env" -f "$work/compose.yml")
  down() { "${compose[@]}" down --remove-orphans -v >/dev/null 2>&1 || true; }
  down
  echo "[$acl/$combo] starting registry + proxy ..."
  "${compose[@]}" up -d consul compat-proxy 2>>"$work/up.log" || { tail -30 "$work/up.log"; down; return 1; }
  "${compose[@]}" up -d --wait consul compat-proxy 2>>"$work/wait.log" || { tail -30 "$work/wait.log"; down; return 1; }
  sleep 2

  echo "[$acl/$combo] running consul-go-tests through proxy ..."
  "${compose[@]}" run --rm sdk-runner 2>&1 | tee "$report/suite.log"
  echo "${PIPESTATUS[0]}" > "$report/suite.rc"

  echo "[$acl/$combo] running curated state scenarios through proxy ..."
  "${compose[@]}" run --rm state-runner 2>&1 | tee "$state_dir/scenario.log"
  echo "${PIPESTATUS[0]}" > "$state_dir/scenario.rc"
  sleep 2
  wc -l "$report"/captures/*.jsonl 2>/dev/null || true

  # Persisted terminal state: probe the registry directly (bypass proxy and
  # SDK cache), restart it, then probe again to prove the state survived.
  echo "[$acl/$combo] capturing persisted state (pre-restart) ..."
  python3 "$SCRIPTS/state_probe.py" "http://127.0.0.1:${direct_port}" \
    "$state_dir/pre.json" --acl "$acl" --token root 2>&1 | tee "$state_dir/probe-pre.log" || true
  "${compose[@]}" restart consul >/dev/null 2>&1 || true
  echo "[$acl/$combo] capturing persisted state (post-restart) ..."
  python3 "$SCRIPTS/state_probe.py" "http://127.0.0.1:${direct_port}" \
    "$state_dir/post.json" --acl "$acl" --token root --wait-seconds 90 \
    2>&1 | tee "$state_dir/probe-post.log" || true

  down
  return 0
}

OFF_B=0; OFF_C=0; ON_B=0; ON_C=0
run_case acl-off baseline || OFF_B=1
run_case acl-off batata   || OFF_C=1
run_case acl-on  baseline || ON_B=1
run_case acl-on  batata   || ON_C=1

echo "[analyze] offline wire diff ..."
python3 "$SCRIPTS/analyze.py" "$REPORT_ROOT" | tee "$REPORT_ROOT/wire-summary.txt"

echo "[state-analyze] offline persisted-state diff ..."
{
  for acl in acl-off acl-on; do
    python3 "$SCRIPTS/state_diff.py" "$REPORT_ROOT" "$acl-batata"
  done
} | tee "$REPORT_ROOT/state-analyzer.txt"

{
  echo "run=${RUN_ID}"
  echo "acl_off_baseline_rc=${OFF_B} acl_off_batata_rc=${OFF_C}"
  echo "acl_on_baseline_rc=${ON_B} acl_on_batata_rc=${ON_C}"
  echo "note=advisory only; verdicts do not affect any gate"
  echo "--- baseline curated state scenarios ---"
  grep -E '^(SCENARIO|SUMMARY)' "$REPORT_ROOT/acl-off/baseline/state/scenario.log" 2>/dev/null || true
  echo "--- batata curated state scenarios ---"
  grep -E '^(SCENARIO|SUMMARY)' "$REPORT_ROOT/acl-off/batata/state/scenario.log" 2>/dev/null || true
  echo "--- baseline wire summary ---"
  cat "$REPORT_ROOT/wire-summary.txt" 2>/dev/null || true
  echo "--- state analyzer ---"
  cat "$REPORT_ROOT/state-analyzer.txt" 2>/dev/null || true
} > "$REPORT_ROOT/summary.txt"
echo "=== done; report: $REPORT_ROOT/summary.txt ==="
exit 0
