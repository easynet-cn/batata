#!/usr/bin/env bash
# Run the unmodified Rust SDK E2E suites (batata-client-tests and
# batata-maintainer-tests) against upstream Nacos 3.3.2 and batata.
#
# The Rust SDKs are first-class Nacos-compatible clients, so failures against
# upstream Nacos are treated as client defects to triage. Advisory only: this
# harness never gates CI.
#
# Usage: run_ab.sh [run_id]
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/nacos/rust-sdk-ab"
SCRIPTS="$ASSETS/scripts"
RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"

DATA_ROOT="$REPO/data/compat-rust-sdk-ab/$RUN_ID"
REPORT_ROOT="$REPO/reports/compat-rust-sdk-ab/$RUN_ID"
mkdir -p "$DATA_ROOT" "$REPORT_ROOT"

echo "=== rust-sdk-ab run=${RUN_ID} ==="
echo "data_root=${DATA_ROOT}"
echo "report_root=${REPORT_ROOT}"

run_side() {
  local combo="$1"
  local work="$DATA_ROOT/$combo"
  local report="$REPORT_ROOT/$combo"
  local http_port grpc_port
  case "$combo" in
    baseline) http_port=19148; grpc_port=20148 ;;
    batata)   http_port=19149; grpc_port=20149 ;;
  esac
  mkdir -p "$work" "$report"
  rm -f "$report/timings.tsv"

  python3 "$SCRIPTS/gen_compose.py" "$combo" "$work/compose.yml" || return 1

  cat > "$work/compose.env" <<EOF
REGISTRY_HTTP_PORT=${http_port}
REGISTRY_GRPC_PORT=${grpc_port}
COMPOSE_PROJECT_NAME=rustsdkab-${combo}-${RUN_ID}
EOF

  local -a compose=(podman compose --env-file "$work/compose.env" -f "$work/compose.yml")
  down() { "${compose[@]}" down --remove-orphans -v >/dev/null 2>&1 || true; }

  down
  echo "[$combo] starting registry ..."
  "${compose[@]}" up -d nacos 2>>"$work/up.log" || {
    echo "[$combo] START FAILED"; tail -40 "$work/up.log"; down; return 1; }
  "${compose[@]}" up -d --wait nacos 2>>"$work/wait.log" || {
    echo "[$combo] NOT HEALTHY"; tail -40 "$work/wait.log"; down; return 1; }
  sleep 3

  # Both upstream Nacos 3.3.2 and batata expose the same first-run admin
  # bootstrap endpoint; neither ships a default `nacos` user with auth on.
  echo "[$combo] initializing admin user ..."
  curl -s -o "$report/init-admin.txt" -w "init_admin_http=%{http_code}\n" -X POST \
    "http://127.0.0.1:${http_port}/nacos/v3/auth/user/admin" \
    -d "username=nacos&password=nacos" || true

  echo "[$combo] running Rust SDK suites against 127.0.0.1:${http_port} ..."
  python3 "$SCRIPTS/run_suite.py" --timing "$REPO/sdk-tests/batata-client-tests" \
    "$report" "127.0.0.1:${http_port}" "/nacos" 2>&1 | tee "$report/client-tests.log"
  python3 "$SCRIPTS/run_suite.py" --timing "$REPO/sdk-tests/batata-maintainer-tests" \
    "$report" "127.0.0.1:${http_port}" "/nacos" 2>&1 | tee "$report/maintainer-tests.log"

  echo "[$combo] probing actual persisted storage ..."
  python3 "$SCRIPTS/storage_probe.py" --addr "127.0.0.1:${http_port}" \
    --side "$combo" --out "$report" 2>&1 | tee "$report/storage-probe.log"

  echo "[$combo] running Rust vs Java client latency probes ..."
  python3 "$SCRIPTS/run_client_probes.py" --addr "127.0.0.1:${http_port}" \
    --side "$combo" --out "$report" 2>&1 | tee "$report/client-probes.log"

  down
  return 0
}

BASE_RC=0
BAT_RC=0
run_side baseline || BASE_RC=1
run_side batata || BAT_RC=1

echo "[analyze] behavior + timing A/B ..."
python3 "$SCRIPTS/analyze.py" "$REPORT_ROOT" | tee "$REPORT_ROOT/behavior-summary.txt"

echo "[analyze] storage diff + root-cause classification ..."
python3 "$SCRIPTS/root_cause.py" "$REPORT_ROOT" --repo "$REPO" \
  --nacos-src "$HOME/work/github/easynet-cn/nacos" | tee "$REPORT_ROOT/root-cause-summary.txt"

{
  echo "run=${RUN_ID}"
  echo "baseline_rc=${BASE_RC}"
  echo "batata_rc=${BAT_RC}"
  echo "note=advisory only; verdicts do not affect any gate"
  echo "--- behavior ---"
  cat "$REPORT_ROOT/behavior-summary.txt" 2>/dev/null || true
  echo "--- timing ---"
  cat "$REPORT_ROOT/timing-summary.txt" 2>/dev/null || true
  echo "--- root cause ---"
  cat "$REPORT_ROOT/root-cause-summary.txt" 2>/dev/null || true
} > "$REPORT_ROOT/summary.txt"

echo "=== done; report: $REPORT_ROOT/summary.txt ==="
# Advisory: always succeed so this never blocks CI/gates.
exit 0
