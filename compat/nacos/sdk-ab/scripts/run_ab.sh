#!/usr/bin/env bash
# Run the UNMODIFIED sdk-tests suites (Java + Go) against upstream Nacos 3.3.1
# and batata through the recording proxy, then produce three comparisons:
#   - per-case behaviour A/B (Surefire XML / go test JSON)
#   - per-language wire A/B (reused sdk-diff analyzer)
#   - cross-language wire shape diff (Java vs Go)
#
# Everything is advisory: verdicts never fail a build gate; exit code is 0.
#
# Usage: run_ab.sh [run_id]
set -uo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/nacos/sdk-ab"
SCRIPTS="$ASSETS/scripts"
RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"

DATA_ROOT="$REPO/data/compat-sdk-ab/$RUN_ID"
REPORT_ROOT="$REPO/reports/compat-sdk-ab/$RUN_ID"
mkdir -p "$DATA_ROOT" "$REPORT_ROOT"

echo "=== sdk-ab A/B run=${RUN_ID} ==="
echo "data_root=${DATA_ROOT}"
echo "report_root=${REPORT_ROOT}"

run_case() {
  local lang="$1" combo="$2"
  local work="$DATA_ROOT/$lang-$combo"
  local report="$REPORT_ROOT/$lang/$combo"
  mkdir -p "$work" "$report/captures" "$report/results"

  python3 "$SCRIPTS/gen_compose.py" "$combo" "$lang" "$work/compose.yml" || return 1

  # Dedicated host port per (lang,combo) so a hung side cannot collide.
  local reg_port
  case "$lang-$combo" in
    java-baseline) reg_port=19048 ;;
    java-batata)   reg_port=19049 ;;
    go-baseline)   reg_port=19050 ;;
    go-batata)     reg_port=19051 ;;
    *)             reg_port=19060 ;;
  esac

  cat > "$work/compose.env" <<EOF
CAPTURE_DIR=${report}/captures
RESULT_DIR=${report}/results
REGISTRY_PORT=${reg_port}
COMPOSE_PROJECT_NAME=sdkab-${lang}-${combo}-${RUN_ID}
EOF

  local -a compose=(podman compose --env-file "$work/compose.env" -f "$work/compose.yml")
  down() { "${compose[@]}" down --remove-orphans -v >/dev/null 2>&1 || true; }

  down
  echo "[$lang/$combo] starting registry + proxy ..."
  "${compose[@]}" up -d nacos compat-proxy 2>>"$work/up.log" || {
    echo "[$lang/$combo] START FAILED"; tail -40 "$work/up.log"; down; return 1; }
  "${compose[@]}" up -d --wait nacos compat-proxy 2>>"$work/wait.log" || {
    echo "[$lang/$combo] NOT HEALTHY"; tail -40 "$work/wait.log"; down; return 1; }
  sleep 3

  echo "[$lang/$combo] running sdk-tests ($lang) ..."
  "${compose[@]}" run --rm sdk-runner 2>&1 | tee "$report/suite.log"
  local suite_rc=${PIPESTATUS[0]}
  echo "$suite_rc" > "$report/suite.rc"

  sleep 2
  echo "[$lang/$combo] suite exit=${suite_rc}; captures/results:"
  wc -l "$report"/captures/*.jsonl 2>/dev/null || true
  ls -1 "$report"/results 2>/dev/null | head -5 || true
  down
  return 0
}

BASE_J=0; BAT_J=0; BASE_G=0; BAT_G=0
run_case java baseline || BASE_J=1
run_case java batata   || BAT_J=1
run_case go   baseline || BASE_G=1
run_case go   batata   || BAT_G=1

echo "[compare] behaviour A/B ..."
python3 "$SCRIPTS/compare_behavior.py" "$REPORT_ROOT" | tee "$REPORT_ROOT/behavior.txt"
echo "[compare] wire A/B + cross-language ..."
python3 "$SCRIPTS/compare_wire.py" "$REPORT_ROOT" | tee "$REPORT_ROOT/wire.txt"

{
  echo "run=${RUN_ID}"
  echo "--- images ---"
  for image in \
    "docker.io/nacos/nacos-server:v3.3.1" \
    "${BATATA_IMAGE:-batata-compat:local}" \
    "${PROXY_IMAGE:-batata-sdk-diff-proxy:local}" \
    "${JAVA_IMAGE:-batata-sdk-ab-java:local}" \
    "${GO_IMAGE:-batata-sdk-ab-go:local}"; do
    digest=$(podman image inspect --format '{{.Id}}' "$image" 2>/dev/null || echo MISSING)
    echo "${image}=${digest}"
  done
  echo "java_baseline_rc=${BASE_J}"
  echo "java_batata_rc=${BAT_J}"
  echo "go_baseline_rc=${BASE_G}"
  echo "go_batata_rc=${BAT_G}"
  echo "note=advisory only; verdicts do not affect any gate"
  echo "--- auth setup ---"
  echo "Auth is ON on both sides. Each runner bootstraps nacos/nacos through"
  echo "/v3/auth/user/admin before starting the suite, so SDK credentials are"
  echo "real on both baseline and batata. Tokens/passwords are redacted in wire"
  echo "reports. Auth-plugin-specific cases (AK/SK etc.) remain out of scope."
  echo "--- behaviour ---"; cat "$REPORT_ROOT/behavior.txt" 2>/dev/null || true
  echo "--- wire ---"; cat "$REPORT_ROOT/wire.txt" 2>/dev/null || true
} > "$REPORT_ROOT/summary.txt"

echo "=== done; report: $REPORT_ROOT/summary.txt ==="
exit 0
