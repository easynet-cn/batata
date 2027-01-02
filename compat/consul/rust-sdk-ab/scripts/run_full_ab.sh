#!/usr/bin/env bash
# Full-suite Rust Consul SDK A/B: run ALL 129 cases of
# `sdk-tests/batata-consul-client-tests` unmodified against upstream Consul
# 2.1.1 and batata (ACL-off), then diff behaviour, captured wire and the
# full-suite persisted state (zero-filter, no identity prefix).
#
# Advisory only: verdicts never affect any gate; this script exits 0.
#
# Usage: run_full_ab.sh [run_id]
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/consul/rust-sdk-ab"
SCRIPTS="$ASSETS/scripts"
SDK_DIFF_SCRIPTS="$REPO/compat/consul/sdk-diff/scripts"
RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"

DATA_ROOT="$REPO/data/compat-consul-rust-full/$RUN_ID"
REPORT_ROOT="$REPO/reports/compat-consul-rust-full/$RUN_ID"
mkdir -p "$DATA_ROOT" "$REPORT_ROOT"

echo "=== consul rust-sdk full-suite A/B run=${RUN_ID} ==="

run_side() {
  local combo="$1" port direct_port
  local work="$DATA_ROOT/$combo"
  local report="$REPORT_ROOT/$combo"
  mkdir -p "$work" "$report/captures" "$report/state"
  python3 "$SCRIPTS/gen_compose.py" "$combo" acl-off "$work/compose.yml" || return 1
  case "$combo" in
    baseline) port=19280; direct_port=19284 ;;
    batata)   port=19281; direct_port=19285 ;;
    *)        port=19286; direct_port=19290 ;;
  esac
  cat > "$work/compose.env" <<EOF
CAPTURE_DIR=${report}/captures
CONSUL_PORT=${port}
REGISTRY_DIRECT_PORT=${direct_port}
COMPOSE_PROJECT_NAME=condrustfull-${combo}-${RUN_ID}
EOF
  local -a compose=(podman compose --env-file "$work/compose.env" -f "$work/compose.yml")
  down() { "${compose[@]}" down --remove-orphans -v >/dev/null 2>&1 || true; }
  down
  "${compose[@]}" up -d consul compat-proxy 2>>"$work/up.log" || { tail -30 "$work/up.log"; down; return 1; }
  "${compose[@]}" up -d --wait consul compat-proxy 2>>"$work/wait.log" || { tail -30 "$work/wait.log"; down; return 1; }
  sleep 2

  echo "[$combo] running 129-case batata-consul-client-tests ..."
  BATATA_CONSUL_CLIENT_ADDR="http://127.0.0.1:${port}" \
  BATATA_CONSUL_CLIENT_TOKEN="" \
    cargo test --manifest-path "$REPO/sdk-tests/batata-consul-client-tests/Cargo.toml" \
    --offline --no-fail-fast -- --test-threads=1 > "$report/suite.log" 2>&1
  echo "$?" > "$report/suite.rc"

  echo "[$combo] probing full-suite persisted state ..."
  python3 "$SDK_DIFF_SCRIPTS/state_probe.py" "http://127.0.0.1:${direct_port}" \
    "$report/state/full.json" --acl acl-off \
    --name-prefix "" --key-prefix "" --node-name "" --expect-min-kv 0 \
    > "$report/state/probe.log" 2>&1 || true
  grep -E "STATE_HEALTH=|counts=" "$report/state/probe.log" >> "$report/state/probe-summary.txt" || true
  down
  return 0
}

BASE_RC=0; BAT_RC=0
run_side baseline || BASE_RC=1
run_side batata   || BAT_RC=1

echo "[analyze] full-suite behaviour A/B ..."
python3 "$SCRIPTS/analyze_full.py" "$REPORT_ROOT" | tee "$REPORT_ROOT/behavior-summary.txt"
echo "[analyze] full-suite response/wire A/B ..."
mkdir -p "$REPORT_ROOT/acl-off/baseline" "$REPORT_ROOT/acl-off/batata"
mkdir -p "$REPORT_ROOT/acl-off/baseline/captures" "$REPORT_ROOT/acl-off/batata/captures"
cp -f "$REPORT_ROOT/baseline/captures/consul-http.jsonl" \
  "$REPORT_ROOT/acl-off/baseline/captures/consul-http.jsonl" 2>/dev/null || true
cp -f "$REPORT_ROOT/batata/captures/consul-http.jsonl" \
  "$REPORT_ROOT/acl-off/batata/captures/consul-http.jsonl" 2>/dev/null || true
python3 "$SDK_DIFF_SCRIPTS/analyze.py" "$REPORT_ROOT" | tee "$REPORT_ROOT/wire-summary.txt"
echo "[analyze] full-suite persisted-state A/B ..."
python3 "$REPO/compat/_shared/storage_diff.py" \
  "$REPORT_ROOT/baseline/state/full.json" \
  "$REPORT_ROOT/batata/state/full.json" \
  "$REPORT_ROOT/storage-diff.tsv" \
  "$REPORT_ROOT/storage-diff-summary.txt" --align-generated | tee "$REPORT_ROOT/state-analyzer.txt"

{
  echo "run=${RUN_ID}"
  echo "baseline_suite_rc=${BASE_RC}"
  echo "batata_suite_rc=${BAT_RC}"
  echo "note=advisory only; verdicts do not affect any gate"
  echo "--- behaviour ---"; cat "$REPORT_ROOT/behavior-summary.txt"
  echo "--- wire (full-suite) ---"; cat "$REPORT_ROOT/wire-summary.txt"
  echo "--- storage (full-suite) ---"; cat "$REPORT_ROOT/state-analyzer.txt"
} > "$REPORT_ROOT/summary.txt"
echo "report: $REPORT_ROOT/summary.txt"
exit 0
