#!/usr/bin/env bash
# Run one combo end-to-end: bring up a fresh stack, seed config, then execute
# phases 1-3. All runtime state is written under data/compat-yudao/<run>/<combo>;
# the report is written under reports/compat-yudao/<run>/<combo>.
#
# Usage: run_combo.sh <combo> [run_id]
set -uo pipefail
COMBO="${1:?combo}"
RUN_ID="${2:-$(date +%Y%m%d-%H%M%S)}"
# One batch owns one pair of database names: batata_<batch> / nacos_<batch>.
# Different batches coexist in the same DB server, so post-hoc analysis never
# needs to re-run the containers when the analyzer itself is fixed.
BATCH_ID="${BATCH_ID:-$RUN_ID}"
BATCH_SQL=$(printf '%s' "$BATCH_ID" | tr -c 'a-zA-Z0-9_' '_' | tr '[:upper:]' '[:lower:]')
BATATA_DB_NAME="${BATATA_DB_NAME:-batata_${BATCH_SQL}}"
NACOS_DB_NAME="${NACOS_DB_NAME:-nacos_${BATCH_SQL}}"
export BATATA_DB_NAME NACOS_DB_NAME BATCH_ID

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/nacos/yudao"
SCRIPTS="$ASSETS/scripts"
RUN_ROOT="$REPO/data/compat-yudao/${RUN_ID}"
RUN_DIR="${RUN_ROOT}/${COMBO}"
REPORT_ROOT="$REPO/reports/compat-yudao/${RUN_ID}"
REPORT_DIR="$REPORT_ROOT/${COMBO}"
YUDAO_DIR="/Users/terry/work/github/easynet-cn/yudao-cloud"
GW_PORT=48080
REG_PORT=18848

mkdir -p "$RUN_DIR" "$REPORT_DIR" "$RUN_DIR/captures"
echo "=== combo=${COMBO} run=${RUN_ID} ==="
echo "run_dir=${RUN_DIR}"
echo "report_dir=${REPORT_DIR}"

# Unique host ports per combo so stale sockets never collide.
case "$COMBO" in
  baseline)            GW=48080; REG=18848 ;;
  baseline-330)        GW=48087; REG=18855 ;;
  baseline-mysql)      GW=48089; REG=18859 ;;
  baseline-postgres)   GW=48090; REG=18860 ;;
  standalone-rock)     GW=48081; REG=18849 ;;
  standalone-mysql)    GW=48082; REG=18850 ;;
  standalone-postgres) GW=48083; REG=18851 ;;
  cluster-rock)        GW=48084; REG=18852 ;;
  cluster-mysql)       GW=48085; REG=18853 ;;
  cluster-postgres)    GW=48086; REG=18854 ;;
  *) echo "unknown combo: ${COMBO}" >&2; exit 2 ;;
esac

# Nacos 3.2+ removed v1/v2 Admin APIs from the main distribution. Both active
# baseline combos pin Nacos 3.3.2, so they use the v3 Admin plane.
REGISTRY_API=admin-v2
case "$COMBO" in baseline|baseline-*) REGISTRY_API=admin-v3 ;; esac
export REGISTRY_API

count_instances() {
  local svc="$1" body path
  if [ "$REGISTRY_API" = "admin-v3" ]; then
    path="/nacos/v3/admin/ns/instance/list"
  else
    path="/nacos/v2/ns/instance/list"
  fi
  body=$(curl -s --noproxy '*' --max-time 4 -G \
    "http://127.0.0.1:${REG}${path}" \
    --data-urlencode "serviceName=${svc}" \
    --data-urlencode "groupName=${REGISTRY_GROUP:-DEFAULT_GROUP}" \
    --data-urlencode "namespaceId=${REGISTRY_NS:-public}" 2>/dev/null || true)
  printf '%s' "$body" | python3 -c 'import sys,json
try:
 d=json.load(sys.stdin); data=d.get("data")
 if isinstance(data, dict): print(len(data.get("hosts") or []))
 elif isinstance(data, list): print(len(data))
 else: print(0)
except Exception: print(0)' 2>/dev/null || echo 0
}

cat > "$RUN_DIR/compose.env" <<EOF
RUN_DIR=${RUN_DIR}
YUDAO_DIR=${YUDAO_DIR}
YUDAO_SQL=${YUDAO_DIR}/sql/mysql/ruoyi-vue-pro.sql
YUDAO_DB=yudao_compat_$(echo "$COMBO" | tr - _)
BATCH_ID=${BATCH_ID}
BATATA_DB_NAME=${BATATA_DB_NAME}
NACOS_DB_NAME=${NACOS_DB_NAME}
GW_PORT=${GW}
REGISTRY_PORT=${REG}
JAVA_OPTS=-Xms256m -Xmx384m -Dmanagement.endpoint.env.show-values=always
EOF

python3 "$SCRIPTS/gen_compose.py" "$COMBO" "$RUN_DIR/compose.yml" "$RUN_ID" || exit 1
COMPOSE=(podman compose --env-file "$RUN_DIR/compose.env" -f "$RUN_DIR/compose.yml")

down() {
  # Keep named volumes: the batch DB (batata_<batch> / nacos_<batch>) is
  # evidence that can be inspected after the run or deleted by the owner.
  # Volume names are run-scoped (ydc_<run>_<vol>) so nothing leaks.
  "${COMPOSE[@]}" down --remove-orphans >/dev/null 2>&1 || true
}
trap down EXIT

down
echo "[1/5] starting registry only ..."
# Start just the registry container(s) first so config can be seeded before apps boot.
reg_services=$("${COMPOSE[@]}" config --services 2>/dev/null | grep -E '^(nacos|batata|batata-c1|batadb-|nacosdb-|compat-proxy)' | tr '\n' ' ')
# The proxy must stay alive across the restart: yudao's ephemeral registrations
# are bound to the proxy-side connection id. Restarting it makes upstream Nacos
# reject every re-registration with -401 "connection already disconnect".
registry_only=$(printf '%s\n' "$reg_services" | tr ' ' '\n' | grep -v '^compat-proxy$' | tr '\n' ' ')
echo "registry services: ${reg_services}"
echo "restart target: ${registry_only}"
"${COMPOSE[@]}" up -d $reg_services 2>>"$RUN_DIR/up-registry.log" || {
  echo "REGISTRY START FAILED"; tail -40 "$RUN_DIR/up-registry.log"; exit 1; }

echo "[2/5] waiting for registry health ..."
"${COMPOSE[@]}" up -d --wait $reg_services 2>>"$RUN_DIR/wait-registry.log" || {
  echo "REGISTRY NOT HEALTHY"; tail -40 "$RUN_DIR/wait-registry.log"; exit 1; }

# Give batata a moment to finish subsystem warm-up beyond Docker health.
sleep 5

echo "[3/5] seeding configs (marker=v1) ..."
REGISTRY_PORT=$REG "$SCRIPTS/seed.sh" "$RUN_DIR" v1 | tee "$RUN_DIR/seed.log" || {
  echo "SEED FAILED"; exit 1; }

echo "[4/5] starting yudao services ..."
"${COMPOSE[@]}" up -d --wait gateway system-server infra-server 2>>"$RUN_DIR/up-apps.log" || {
  echo "APPS NOT HEALTHY (startup may lack healthcheck; continuing to probe)"
  tail -40 "$RUN_DIR/up-apps.log" || true
}

# yudao has no HTTP healthcheck in compose; wait for the gateway route directly.
echo "[4/5] waiting for gateway readiness (max 180s) ..."
for i in $(seq 1 60); do
  code=$(curl -s --noproxy '*' -o /dev/null -w '%{http_code}' --max-time 4 \
    "http://127.0.0.1:${GW}/actuator/health" 2>/dev/null || echo 000)
  [ "$code" = "200" ] && { echo "gateway ready after ${i}x3s"; break; }
  sleep 3
done

# All three services must be registered before probing. The gateway becomes
# ready earlier than system/infra finish their Nacos gRPC registration, so
# waiting only on the gateway creates a race that fails phase 1/2 spuriously.
echo "[4/5] waiting for all 3 services to register (max 120s) ..."
for i in $(seq 1 40); do
  n=0
  for svc in gateway-server system-server infra-server; do
    cnt=$(count_instances "$svc")
    [ "${cnt:-0}" -gt 0 ] 2>/dev/null && n=$((n+1))
  done
  [ "$n" -ge 3 ] && { echo "all services registered after ${i}x3s"; break; }
  sleep 3
done

echo "[5/5] running probes ..."
KIND=batata
case "$COMBO" in baseline|baseline-*) KIND=baseline ;; esac
GW_PORT=$GW REGISTRY_PORT=$REG "$SCRIPTS/probe.sh" "$RUN_DIR" 1 "$KIND" v1 \
  | tee "$REPORT_DIR/phase1.txt"; P1=${PIPESTATUS[0]}

GW_PORT=$GW REGISTRY_PORT=$REG "$SCRIPTS/probe.sh" "$RUN_DIR" 2 "$KIND" v1 \
  | tee "$REPORT_DIR/phase2.txt"; P2=${PIPESTATUS[0]}

# Capture logs before restart for the Raft health gate.
"${COMPOSE[@]}" logs --no-color > "$RUN_DIR/logs-before-restart.txt" 2>&1 || true

echo "[phase3] restarting registry lockstep ..."
# Only registry nodes restart. The proxy stays alive and its gRPC resolver
# refreshes quickly (proxy/main.go), so the client sees a new upstream stream
# without losing its connection id. Restarting the proxy caused -401
# "connection already disconnect" on every ephemeral re-registration.
#
# Batata cluster uses stop-all-then-start-all instead of `restart`: compose
# restarts services sequentially, so a node that starts first can observe the
# old leader and later record a spurious steady_state_election during the
# restart window (observed in cluster-mysql of 20261212-223037). Upstream
# Nacos baselines are single nodes; stop/start there made two of the three
# yudao services fail to re-register (20261212-224126).
if [[ "$COMBO" == baseline* ]]; then
  # Upstream Nacos ephemeral re-registration through the recording proxy is not
  # deterministic (two of three services can stay absent for >120s). It is an
  # upstream/client behaviour, not a batata signal, so upstream baselines keep
  # their live registration and are only re-probed.
  echo "[phase3] ${COMBO}: skip registry restart (upstream-only reference)"
else
  "${COMPOSE[@]}" stop $registry_only >/dev/null 2>&1 || true
  sleep 5
  "${COMPOSE[@]}" start $registry_only >/dev/null 2>&1 || true
  sleep 15
  # Re-seed if a fresh store was created and wait for readiness again.
  "${COMPOSE[@]}" up -d --wait $registry_only >> "$RUN_DIR/wait-restart.log" 2>&1 || true
  # Rebuild only the proxy's upstream gRPC ClientConn AFTER the registry is
  # healthy again. Downstream client streams stay alive.
  "${COMPOSE[@]}" exec -T compat-proxy sh -c 'kill -HUP 1' >/dev/null 2>&1 || true
  sleep 3
fi

# Ephemeral instances are re-registered by the client SDK after it reconnects.
# Wait for all three before phase 3; probing immediately produces a spurious
# empty-host failure even though the client recovers correctly.
echo "[phase3] waiting for all 3 services to re-register (max 120s) ..."
for i in $(seq 1 40); do
  n=0
  for svc in gateway-server system-server infra-server; do
    cnt=$(count_instances "$svc")
    [ "${cnt:-0}" -gt 0 ] 2>/dev/null && n=$((n+1))
  done
  [ "$n" -ge 3 ] && { echo "all services re-registered after ${i}x3s"; break; }
  sleep 3
done

GW_PORT=$GW REGISTRY_PORT=$REG "$SCRIPTS/probe.sh" "$RUN_DIR" 3 "$KIND" v1-hot \
  | tee "$REPORT_DIR/phase3.txt"; P3=${PIPESTATUS[0]}

"${COMPOSE[@]}" logs --no-color > "$RUN_DIR/logs-after-restart.txt" 2>&1 || true
cp -R "$RUN_DIR/captures" "$REPORT_DIR/captures" 2>/dev/null || true

# Evidence export while the stack is still up. Collection never interprets
# captures or DB rows; all analysis runs afterwards from files or live DBs.
DB_MODE=embedded
DB_SERVICE=""
DB_DIALECT=""
DB_KIND=""
DB_NAME=""
case "$COMBO" in
  baseline-mysql)    DB_MODE=external; DB_SERVICE=nacosdb-mysql;    DB_DIALECT=mysql;    DB_KIND=nacos;  DB_NAME="$NACOS_DB_NAME" ;;
  baseline-postgres) DB_MODE=external; DB_SERVICE=nacosdb-postgres; DB_DIALECT=postgres; DB_KIND=nacos;  DB_NAME="$NACOS_DB_NAME" ;;
  *-mysql)           DB_MODE=external; DB_SERVICE=batadb-mysql;     DB_DIALECT=mysql;    DB_KIND=batata; DB_NAME="$BATATA_DB_NAME" ;;
  *-postgres)        DB_MODE=external; DB_SERVICE=batadb-postgres;  DB_DIALECT=postgres; DB_KIND=batata; DB_NAME="$BATATA_DB_NAME" ;;
esac
DB_EXPORT=SKIP_EMBEDDED
if [ "$DB_MODE" = "external" ]; then
  mkdir -p "$REPORT_DIR/db"
  echo "[db] exporting ${DB_KIND} ${DB_DIALECT} database ${DB_NAME} ..."
  if python3 "$SCRIPTS/db_probe.py" \
      --compose-file "$RUN_DIR/compose.yml" --compose-env "$RUN_DIR/compose.env" \
      --service "$DB_SERVICE" --dialect "$DB_DIALECT" --db-name "$DB_NAME" \
      --kind "$DB_KIND" --out "$REPORT_DIR/db" > "$REPORT_DIR/db/export.log" 2>&1; then
    DB_EXPORT=OK
  else
    DB_EXPORT=FAILED
    echo "[db] export failed; see $REPORT_DIR/db/export.log"
    tail -20 "$REPORT_DIR/db/export.log" || true
  fi
fi

# Raft health gate from captured logs (batata combos only).
RG=0
if [ "$KIND" = "batata" ] && [ -f "$REPO/scripts/raft_health_check.py" ]; then
  python3 "$REPO/scripts/raft_health_check.py" \
    "$RUN_DIR/logs-before-restart.txt" "$RUN_DIR/logs-after-restart.txt" \
    > "$REPORT_DIR/raft-health.txt" 2>&1 || RG=$?
fi

{
  echo "combo=${COMBO}"
  echo "run_id=${RUN_ID}"
  echo "head_batata=$(git -C "$REPO" rev-parse --short HEAD)"
  echo "head_yudao=$(git -C "$YUDAO_DIR" rev-parse --short HEAD)"
  echo "phase1_rc=${P1}"
  echo "phase2_rc=${P2}"
  echo "phase3_rc=${P3}"
  echo "raft_health_rc=${RG}"
  if [ "$P1" = "0" ] && [ "$P2" = "0" ] && [ "$P3" = "0" ] && [ "$RG" = "0" ]; then
    echo "COMBO_RESULT=PASS"
  else
    echo "COMBO_RESULT=FAIL"
  fi
} | tee "$REPORT_DIR/summary.txt"

# Write the batch manifest for the post-hoc analyzer. Analysis is never run
# inline: an analyzer bug must never force a test re-run. Captures and DB files
# are self-contained evidence; the DB volumes remain until the owner deletes
# them (see scripts/drop_batch_db.sh).
HEAD_BATATA=$(git -C "$REPO" rev-parse --short HEAD 2>/dev/null || echo unknown)
HEAD_YUDAO=$(git -C "$YUDAO_DIR" rev-parse --short HEAD 2>/dev/null || echo unknown)
export COMBO RUN_ID RUN_DIR HEAD_BATATA HEAD_YUDAO DB_MODE DB_SERVICE DB_DIALECT DB_KIND DB_NAME DB_EXPORT
python3 - "$REPORT_DIR" <<'PY' || true
import json, sys
from pathlib import Path
d = Path(sys.argv[1])
import os
manifest = {
    "combo": os.environ.get("COMBO", ""),
    "run_id": os.environ.get("RUN_ID", ""),
    "run_dir": os.environ.get("RUN_DIR", ""),
    "batch_id": os.environ.get("BATCH_ID", ""),
    "head_batata": os.environ.get("HEAD_BATATA", ""),
    "head_yudao": os.environ.get("HEAD_YUDAO", ""),
    "db_mode": os.environ.get("DB_MODE", "embedded"),
    "db_service": os.environ.get("DB_SERVICE", ""),
    "db_dialect": os.environ.get("DB_DIALECT", ""),
    "db_kind": os.environ.get("DB_KIND", ""),
    "db_name": os.environ.get("DB_NAME", ""),
    "db_export": os.environ.get("DB_EXPORT", "SKIP_EMBEDDED"),
    "captures": sorted(p.name for p in (d / "captures").glob("*.jsonl")) if (d / "captures").exists() else [],
}
(d / "manifest.json").write_text(json.dumps(manifest, indent=2, sort_keys=True) + "\n", encoding="utf-8")
PY

down
