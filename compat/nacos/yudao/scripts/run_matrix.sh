#!/usr/bin/env bash
# Drive the full compatibility matrix: baseline first, then all six batata
# deployment combos. Each combo runs in isolation with fresh volumes.
#
# Usage: run_matrix.sh [run_id] [combo ...]
#   With no combo list, runs the canonical seven (baseline + 6 combos).
#   Additional opt-in baselines (for example baseline-330) may be passed
#   explicitly; they are not part of the default gate.
set -uo pipefail
BASE=$(cd "$(dirname "$0")/../../../../" && pwd)   # repo root
SCRIPTS="$BASE/compat/nacos/yudao/scripts"
RUN_ID="${1:-$(date +%Y%m%d-%H%M%S)}"
shift 2>/dev/null || true

# baseline-mysql / baseline-postgres provide the nacos_<batch> external DB
# counterpart for row-level B-face comparison on both dialects.
ALL=(baseline baseline-mysql baseline-postgres \
     standalone-rock standalone-mysql standalone-postgres \
     cluster-rock cluster-mysql cluster-postgres)
if [ "$#" -gt 0 ]; then COMBOS=("$@"); else COMBOS=("${ALL[@]}"); fi

echo "=== compat-yudao matrix run=${RUN_ID} combos=${COMBOS[*]} ==="
echo "batata HEAD: $(git -C "$BASE" rev-parse --short HEAD)"
echo "yudao HEAD:  $(git -C /Users/terry/work/github/easynet-cn/yudao-cloud rev-parse --short HEAD)"

SUMMARY="$BASE/reports/compat-yudao/${RUN_ID}/matrix-summary.tsv"
mkdir -p "$(dirname "$SUMMARY")"
printf 'combo\tphase1\tphase2\tphase3\traft\tresult\n' > "$SUMMARY"

for combo in "${COMBOS[@]}"; do
  echo ""
  echo "############################################################"
  echo "# COMBO: ${combo}"
  echo "############################################################"
  # One batch id per combo => batata_<batch> / nacos_<batch> never collide
  # between combos or between matrix runs.
  BATCH_ID="${RUN_ID}_${combo}" bash "$SCRIPTS/run_combo.sh" "$combo" "$RUN_ID" \
    > "$BASE/reports/compat-yudao/${RUN_ID}/${combo}.driver.log" 2>&1
  rc=$?
  s="$BASE/reports/compat-yudao/${RUN_ID}/${combo}/summary.txt"
  if [ -f "$s" ]; then
    p1=$(grep '^phase1_rc=' "$s" | cut -d= -f2)
    p2=$(grep '^phase2_rc=' "$s" | cut -d= -f2)
    p3=$(grep '^phase3_rc=' "$s" | cut -d= -f2)
    rg=$(grep '^raft_health_rc=' "$s" | cut -d= -f2)
    res=$(grep '^COMBO_RESULT=' "$s" | cut -d= -f2)
    printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$combo" "$p1" "$p2" "$p3" "$rg" "$res" >> "$SUMMARY"
  else
    printf '%s\t-\t-\t-\t-\tDRIVER_FAIL(rc=%s)\n' "$combo" "$rc" >> "$SUMMARY"
  fi
  echo "combination ${combo} done (driver rc=${rc})"
  # Ensure nothing leaks between combos.
  sleep 5
done

echo ""
echo "=== MATRIX SUMMARY ==="
cat "$SUMMARY"
