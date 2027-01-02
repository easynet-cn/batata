#!/usr/bin/env bash
# Consul Rust SDK A/B: run the 9 deterministic scenarios through the dumb
# recording proxy with BOTH `batata-consul-client` (Rust) and the official
# `github.com/hashicorp/consul/api` (Go) against upstream Consul 2.1.1 and
# batata under ACL-off and ACL-on. Each driver gets a fresh registry so fixed
# identities (e.g. sdkdiff-policy) never collide across client families.
#
# Advisory only: verdicts do not affect any gate; this script exits 0.
#
# Usage: run_ab.sh [run_id]
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/consul/rust-sdk-ab"
SCRIPTS="$ASSETS/scripts"
SDK_DIFF_SCRIPTS="$REPO/compat/consul/sdk-diff/scripts"
CONSUL_SRC="${CONSUL_SRC:-$HOME/work/github/easynet-cn/consul}"
RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"

DATA_ROOT="$REPO/data/compat-consul-rust-sdk-ab/$RUN_ID"
REPORT_ROOT="$REPO/reports/compat-consul-rust-sdk-ab/$RUN_ID"
mkdir -p "$DATA_ROOT" "$REPORT_ROOT"

echo "=== consul rust-sdk-ab run=${RUN_ID} ==="
echo "data_root=${DATA_ROOT}"
echo "report_root=${REPORT_ROOT}"

run_case() {
  local acl="$1" combo="$2" family="$3"
  local work="$DATA_ROOT/$acl-$combo-$family"
  local report="$REPORT_ROOT/$acl/$combo"
  local state_dir="$report/state"
  if [ "$family" = "go" ]; then state_dir="$report/state-go"; fi
  local capture_dir="$report/captures"
  mkdir -p "$work" "$capture_dir" "$state_dir"

  python3 "$SCRIPTS/gen_compose.py" "$combo" "$acl" "$work/compose.yml" || return 1
  local port direct_port
  case "$acl-$combo-$family" in
    acl-off-baseline-go)   port=19240; direct_port=19244 ;;
    acl-off-baseline-rust) port=19241; direct_port=19245 ;;
    acl-off-batata-go)     port=19242; direct_port=19246 ;;
    acl-off-batata-rust)   port=19243; direct_port=19247 ;;
    acl-on-baseline-go)    port=19248; direct_port=19252 ;;
    acl-on-baseline-rust)  port=19249; direct_port=19253 ;;
    acl-on-batata-go)      port=19250; direct_port=19254 ;;
    acl-on-batata-rust)    port=19251; direct_port=19255 ;;
    *)                     port=19260; direct_port=19264 ;;
  esac
  cat > "$work/compose.env" <<EOF
CAPTURE_DIR=${capture_dir}
CONSUL_PORT=${port}
REGISTRY_DIRECT_PORT=${direct_port}
COMPOSE_PROJECT_NAME=condrust-${acl}-${combo}-${family}-${RUN_ID}
EOF

  local -a compose=(podman compose --env-file "$work/compose.env" -f "$work/compose.yml")
  down() { "${compose[@]}" down --remove-orphans -v >/dev/null 2>&1 || true; }
  down
  echo "[$acl/$combo/$family] starting registry + proxy ..."
  "${compose[@]}" up -d consul compat-proxy 2>>"$work/up.log" || { tail -30 "$work/up.log"; down; return 1; }
  "${compose[@]}" up -d --wait consul compat-proxy 2>>"$work/wait.log" || { tail -30 "$work/wait.log"; down; return 1; }
  sleep 2
  # Warm up directly against the registry (bypassing the proxy): upstream
  # Consul 2.1.1's first ACL-authorized write can take seconds while leader
  # caches settle, which would otherwise skew the first SDK scenario latency.
  curl -sf -X PUT -H "X-Consul-Token: root" -d warmup \
    "http://127.0.0.1:${direct_port}/v1/kv/sdkdiff/warmup" >/dev/null || true
  curl -sf -X DELETE -H "X-Consul-Token: root" \
    "http://127.0.0.1:${direct_port}/v1/kv/sdkdiff/warmup" >/dev/null || true

  echo "[$acl/$combo/$family] running ${family} SDK scenarios through proxy ..."
  "${compose[@]}" run --rm "${family}-runner" 2>&1 | tee "$report/${family}-scenario.log"
  echo "${PIPESTATUS[0]}" > "$report/${family}-scenario.rc"
  # Keep Go and Rust proxy captures cleanly separated for client wire diff.
  # Rust stays at consul-http.jsonl (consumed by sdk-diff/analyze.py);
  # Go is moved aside to go.jsonl (consumed by our analyze.py).
  if [ "$family" = "go" ]; then
    mv "$capture_dir/consul-http.jsonl" "$capture_dir/go.jsonl" 2>/dev/null || true
  fi
  sleep 2
  wc -l "$capture_dir"/*.jsonl 2>/dev/null || true

  echo "[$acl/$combo/$family] capturing persisted state (pre-restart) ..."
  python3 "$SDK_DIFF_SCRIPTS/state_probe.py" "http://127.0.0.1:${direct_port}" \
    "$state_dir/pre.json" --acl "$acl" --token root 2>&1 | tee "$state_dir/probe-pre.log" || true
  "${compose[@]}" restart consul >/dev/null 2>&1 || true
  echo "[$acl/$combo/$family] capturing persisted state (post-restart) ..."
  python3 "$SDK_DIFF_SCRIPTS/state_probe.py" "http://127.0.0.1:${direct_port}" \
    "$state_dir/post.json" --acl "$acl" --token root --wait-seconds 90 \
    2>&1 | tee "$state_dir/probe-post.log" || true

  down
  return 0
}

RC=0
for acl in acl-off acl-on; do
  for combo in baseline batata; do
    for family in go rust; do
      run_case "$acl" "$combo" "$family" || RC=1
    done
  done
done

echo "[analyze] Rust wire diff (baseline vs batata) ..."
python3 "$SDK_DIFF_SCRIPTS/analyze.py" "$REPORT_ROOT" | tee "$REPORT_ROOT/wire-summary.txt"

echo "[analyze] persisted-state diff (Rust driver) ..."
{
  for acl in acl-off acl-on; do
    python3 "$SDK_DIFF_SCRIPTS/state_diff.py" "$REPORT_ROOT" "$acl-batata"
  done
} | tee "$REPORT_ROOT/state-analyzer.txt"

echo "[analyze] Rust vs Go behavior + latency + client wire diff ..."
python3 "$SCRIPTS/analyze.py" "$REPORT_ROOT" | tee "$REPORT_ROOT/client-summary.txt"

echo "[analyze] root-cause classification ..."
python3 "$SCRIPTS/root_cause.py" "$REPORT_ROOT" --consul-src "$CONSUL_SRC" \
  | tee "$REPORT_ROOT/root-cause-summary.txt"

{
  echo "run=${RUN_ID}"
  echo "compose_start_failures=${RC}"
  echo "note=advisory only; verdicts do not affect any gate"
  echo "--- behavior ---"
  cat "$REPORT_ROOT/behavior-summary.txt" 2>/dev/null || true
  echo "--- latency ---"
  cat "$REPORT_ROOT/latency-summary.txt" 2>/dev/null || true
  echo "--- wire (Rust baseline vs batata) ---"
  cat "$REPORT_ROOT/wire-summary.txt" 2>/dev/null || true
  echo "--- client wire (Go vs Rust) ---"
  cat "$REPORT_ROOT/wire-client-summary.txt" 2>/dev/null || true
  echo "--- state analyzer ---"
  cat "$REPORT_ROOT/state-analyzer.txt" 2>/dev/null || true
  echo "--- root cause ---"
  cat "$REPORT_ROOT/root-cause-summary.txt" 2>/dev/null || true
} > "$REPORT_ROOT/summary.txt"
echo "=== done; report: $REPORT_ROOT/summary.txt ==="
# Advisory: always succeed so this never blocks CI/gates.
exit 0
