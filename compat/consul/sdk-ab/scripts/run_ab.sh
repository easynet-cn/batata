#!/usr/bin/env bash
# Run the UNMODIFIED consul-go-tests suite against upstream Consul 2.1.1 and
# batata, in two ACL profiles (off/on), then produce the behaviour A/B report.
#
# Everything is advisory: verdicts never fail a build gate; exit code is 0.
#
# Usage: run_ab.sh [run_id]
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/consul/sdk-ab"
SCRIPTS="$ASSETS/scripts"
RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"

DATA_ROOT="$REPO/data/compat-consul-sdk-ab/$RUN_ID"
REPORT_ROOT="$REPO/reports/compat-consul-sdk-ab/$RUN_ID"
mkdir -p "$DATA_ROOT" "$REPORT_ROOT"

echo "=== consul sdk-ab A/B run=${RUN_ID} ==="
echo "data_root=${DATA_ROOT}"
echo "report_root=${REPORT_ROOT}"

run_case() {
  local acl="$1" combo="$2"
  local work="$DATA_ROOT/$acl-$combo"
  local report="$REPORT_ROOT/$acl/$combo"
  mkdir -p "$work" "$report/captures" "$report/results"

  python3 "$SCRIPTS/gen_compose.py" "$combo" "$acl" "$work/compose.yml" || return 1

  # Dedicated host port per (acl, combo) so a hung side cannot collide.
  local consul_port
  case "$acl-$combo" in
    acl-off-baseline) consul_port=19120 ;;
    acl-off-batata)   consul_port=19121 ;;
    acl-on-baseline)  consul_port=19122 ;;
    acl-on-batata)    consul_port=19123 ;;
    *)                consul_port=19130 ;;
  esac

  cat > "$work/compose.env" <<EOF
CAPTURE_DIR=${report}/captures
RESULT_DIR=${report}/results
CONSUL_PORT=${consul_port}
CONSUL_PROXY_PORT=$((consul_port + 20))
COMPOSE_PROJECT_NAME=sdkabc-${acl}-${combo}-${RUN_ID}
EOF

  local -a compose=(podman compose --env-file "$work/compose.env" -f "$work/compose.yml")
  down() { "${compose[@]}" down --remove-orphans -v >/dev/null 2>&1 || true; }

  down
  echo "[$acl/$combo] starting registry ..."
  "${compose[@]}" up -d consul compat-proxy 2>>"$work/up.log" || {
    echo "[$acl/$combo] START FAILED"; tail -40 "$work/up.log"; down; return 1; }
  "${compose[@]}" up -d --wait consul compat-proxy 2>>"$work/wait.log" || {
    echo "[$acl/$combo] NOT HEALTHY"; tail -40 "$work/wait.log"; down; return 1; }
  sleep 2

  echo "[$acl/$combo] running consul-go-tests (unmodified) ..."
  "${compose[@]}" run --rm sdk-runner 2>&1 | tee "$report/suite.log"
  local suite_rc=${PIPESTATUS[0]}
  echo "$suite_rc" > "$report/suite.rc"

  sleep 1
  echo "[$acl/$combo] suite exit=${suite_rc}; results:"
  ls -1 "$report"/results 2>/dev/null | head -5 || true

  # Full-suite persisted-state probe (no sdkdiff- identity filter): reads the
  # registry directly after the 540-case official Go SDK suite finishes.
  local state_dir="$report/state"
  mkdir -p "$state_dir"
  echo "[$acl/$combo] probing full-suite persisted state ..."
  python3 "$REPO/compat/consul/sdk-diff/scripts/state_probe.py" \
    "http://127.0.0.1:${consul_port}" "$state_dir/full.json" \
    --acl "$acl" --token root \
    --name-prefix "" --key-prefix "" --node-name "" --expect-min-kv 0 \
    > "$state_dir/probe.log" 2>&1 || true
  grep -E "STATE_HEALTH=|counts=" "$state_dir/probe.log" >> "$state_dir/probe-summary.txt" || true

  down
  return 0
}

BASE_OFF=0; BAT_OFF=0; BASE_ON=0; BAT_ON=0
run_case acl-off baseline || BASE_OFF=1
run_case acl-off batata   || BAT_OFF=1
run_case acl-on  baseline || BASE_ON=1
run_case acl-on  batata   || BAT_ON=1

echo "[compare] behaviour A/B ..."
python3 "$SCRIPTS/compare_behavior.py" "$REPORT_ROOT" | tee "$REPORT_ROOT/behavior.txt"

echo "[compare] full-suite response/wire A/B ..."
python3 "$REPO/compat/consul/sdk-diff/scripts/analyze.py" "$REPORT_ROOT" \
  | tee "$REPORT_ROOT/wire-summary.txt"

echo "[compare] full-suite persisted-state A/B ..."
for acl in acl-off acl-on; do
  python3 "$REPO/compat/_shared/storage_diff.py" \
    "$REPORT_ROOT/$acl/baseline/state/full.json" \
    "$REPORT_ROOT/$acl/batata/state/full.json" \
    "$REPORT_ROOT/$acl/storage-diff.tsv" \
    "$REPORT_ROOT/$acl/storage-diff-summary.txt" --align-generated \
    | sed "s/^/[$acl] /" | tee -a "$REPORT_ROOT/state-analyzer.txt"
done

{
  echo "run=${RUN_ID}"
  echo "--- images ---"
  for image in \
    "docker.io/hashicorp/consul:2.1.1" \
    "${BATATA_IMAGE:-batata-compat:local}" \
    "${GO_IMAGE:-batata-sdk-ab-consul-go:local}"; do
    digest=$(podman image inspect --format '{{.Id}}' "$image" 2>/dev/null || echo MISSING)
    echo "${image}=${digest}"
  done
  echo "acl_off_baseline_rc=${BASE_OFF}"
  echo "acl_off_batata_rc=${BAT_OFF}"
  echo "acl_on_baseline_rc=${BASE_ON}"
  echo "acl_on_batata_rc=${BAT_ON}"
  echo "note=advisory only; verdicts do not affect any gate"
  echo "--- behaviour ---"; cat "$REPORT_ROOT/behavior.txt" 2>/dev/null || true
  echo "--- wire (full-suite) ---"; cat "$REPORT_ROOT/wire-summary.txt" 2>/dev/null || true
  echo "--- storage (full-suite) ---"; cat "$REPORT_ROOT/state-analyzer.txt" 2>/dev/null || true
} > "$REPORT_ROOT/summary.txt"

echo "=== done; report: $REPORT_ROOT/summary.txt ==="
exit 0
