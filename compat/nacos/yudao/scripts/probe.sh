#!/usr/bin/env bash
# Run the compatibility assertions against the live stack.
# Prints one `PROBE|<name>|<PASS|FAIL>|<detail>` line per assertion and writes a
# machine-readable summary. Exit code 0 iff every assertion passed.
#
# Usage: probe.sh <run_dir> <phase> <baseline|batata> [marker]
#   phase 1: registration + config pull + login + user list
#   phase 2: config hot update + gray routing metadata
#   phase 3: post-restart reconnection sanity
set -uo pipefail
RUN_DIR="${1:?run dir}"
PHASE="${2:?phase}"
KIND="${3:?baseline|batata}"
MARKER="${4:-v1}"
cd "$RUN_DIR"

REGISTRY_URL="http://127.0.0.1:${REGISTRY_PORT:-18848}"
GW_URL="http://127.0.0.1:${GW_PORT:-48080}"
# Nacos 3.2+ removed legacy v2 Admin APIs; the active 3.3.2 baseline uses v3 Admin.
REGISTRY_API="${REGISTRY_API:-admin-v2}"
if [ "$REGISTRY_API" = "admin-v3" ]; then
  CONFIG_PATH="/nacos/v3/admin/cs/config"
  GROUP_KEY="groupName"
  INSTANCE_LIST_PATH="/nacos/v3/admin/ns/instance/list"
else
  CONFIG_PATH="/nacos/v2/cs/config"
  GROUP_KEY="group"
  INSTANCE_LIST_PATH="/nacos/v2/ns/instance/list"
fi
NS="${REGISTRY_NS:-public}"
GROUP="${REGISTRY_GROUP:-DEFAULT_GROUP}"
# yudao requires the tenant-id header on admin-api requests; the seeded admin
# user belongs to tenant 1.
TENANT_ID="${TENANT_ID:-1}"
OUT="${RUN_DIR}/probe-phase${PHASE}.tsv"
: > "$OUT"
FAILS=0

# Monotonic milliseconds for the advisory timing stream. Keep it consistent
# with the proxy's elapsed_ns: timing is evidence, never part of the verdict.
now_ms() { python3 -c 'import time; print(int(time.monotonic()*1000))' 2>/dev/null || echo 0; }
PROBE_START_MS=$(now_ms)

record() {
  local name="$1" ok="$2" detail="$3"
  local verdict ms
  if [ "$ok" = "1" ]; then
    verdict=PASS
  else
    verdict=FAIL
    FAILS=$((FAILS+1))
  fi
  ms=$(( $(now_ms) - PROBE_START_MS ))
  printf 'PROBE|%s|%s|%s\n' "$name" "$verdict" "$detail"
  printf 'TIMING|%s|%s|%s\n' "$name" "$ms" "$verdict"
  printf '%s\t%s\t%s\t%s\n' "$name" "$verdict" "$detail" "$ms" >> "$OUT"
}

http() { curl -s --noproxy '*' --max-time 12 "$@" 2>/dev/null; }

# Read the actual compat.marker value from actuator/env. Spring Boot masks
# property values by default, so the runner enables env.show-values via
# JAVA_OPTS; parsing the JSON avoids matching a masked or unrelated key.
env_marker() {
  http "${GW_URL}/actuator/env" | python3 -c '
import sys, json
try:
    d = json.load(sys.stdin)
    found = []
    for src in d.get("propertySources", []):
        props = src.get("properties") or {}
        v = props.get("compat.marker")
        if v is None:
            continue
        if isinstance(v, dict):
            v = v.get("value")
        found.append((src.get("name", ""), v))
    for name, v in found:
        if "gateway-server-dev.yaml" in name:
            print(v)
            break
    else:
        if found:
            print(found[-1][1])
except Exception:
    pass' 2>/dev/null
}

# ---- registry-side assertions ------------------------------------------------
# V2 naming list is identical on Nacos 3 and batata; grep for service names.
reg_instances() {
  http "${REGISTRY_URL}${INSTANCE_LIST_PATH}" \
    --get --data-urlencode "serviceName=$1" \
    --data-urlencode "groupName=${GROUP}" \
    --data-urlencode "namespaceId=${NS}"
}

if [ "$PHASE" = "1" ] || [ "$PHASE" = "3" ]; then
  for svc in gateway-server system-server infra-server; do
    body=$(reg_instances "$svc")
    # v2/v3-client list wraps hosts under data.hosts; v3 Admin uses a bare
    # data array. Count either shape, then fall back to the raw "ip" count.
    n=$(printf '%s' "$body" | python3 -c 'import sys,json
try:
 d=json.load(sys.stdin); data=d.get("data")
 if isinstance(data, dict): print(len(data.get("hosts") or []))
 elif isinstance(data, list): print(len(data))
 else: print(0)
except Exception: print(0)' 2>/dev/null || echo 0)
    if [ "${n:-0}" -eq 0 ] 2>/dev/null; then
      n=$(printf '%s' "$body" | grep -o '"ip"' | wc -l | tr -d ' ')
    fi
    if [ "${n:-0}" -gt 0 ] 2>/dev/null; then
      record "registration.${svc}" 1 "hosts=${n}"
    else
      record "registration.${svc}" 0 "no instance (body first 160 chars: $(printf '%s' "$body" | head -c 160))"
    fi
  done

  # Config pulled via spring.config.import: assert the actual value, not just
  # the key name (a masked ****** value would otherwise pass).
  marker_value=$(env_marker)
  if [ "$marker_value" = "$MARKER" ]; then
    record "config.pulled" 1 "compat.marker=${marker_value} in /actuator/env"
  else
    record "config.pulled" 0 "compat.marker=${marker_value:-<missing>}, expected ${MARKER}"
  fi

  # Login through the gateway exercises discovery + grayLb + system-server.
  login=$(http -X POST "${GW_URL}/admin-api/system/auth/login" \
    -H 'Content-Type: application/json' \
    -H "tenant-id: ${TENANT_ID}" \
    -d '{"username":"admin","password":"admin123"}' || true)
  token=$(printf '%s' "$login" | python3 -c 'import sys,json
try:
 d=json.load(sys.stdin); print((d.get("data") or {}).get("accessToken",""))
except Exception: print("")' 2>/dev/null || true)
  if [ -n "$token" ]; then
    record "login" 1 "accessToken acquired (len=${#token})"
    # User list page through gateway with bearer token.
    users=$(http "${GW_URL}/admin-api/system/user/page?pageNo=1&pageSize=1" \
      -H "Authorization: Bearer $token" \
      -H "tenant-id: ${TENANT_ID}" || true)
    if printf '%s' "$users" | grep -q '"code":0'; then
      record "user.list" 1 "HTTP 200 code=0"
    else
      record "user.list" 0 "response: $(printf '%s' "$users" | head -c 160)"
    fi
  else
    record "login" 0 "no token; response: $(printf '%s' "$login" | head -c 200)"
    record "user.list" 0 "skipped (no token)"
  fi

  # Raft health gate (batata only): readiness + telemtry-derived liveness.
  if [ "$KIND" = "batata" ]; then
    state=$(http "${REGISTRY_URL}/nacos/v3/admin/core/state" || true)
    ready=$(printf '%s' "$state" | python3 -c 'import sys,json
try:
 d=json.load(sys.stdin); print((d.get("data") or d).get("ready","missing"))
except Exception: print("parse-error")' 2>/dev/null || echo parse-error)
    if [ "$ready" = "true" ]; then
      record "raft.ready" 1 "ready=true"
    else
      record "raft.ready" 0 "ready=$ready (body: $(printf '%s' "$state" | head -c 160))"
    fi
    if [ "$ready" = "true" ]; then
      leader=$(printf '%s' "$state" | python3 -c 'import sys,json
try:
 d=json.load(sys.stdin); d=(d.get("data") or d); print(d.get("raftLeader",""))
except Exception: print("")' 2>/dev/null || true)
      record "raft.leader" 1 "raftLeader=${leader:-<empty/standalone>}"
    fi
  fi
fi

if [ "$PHASE" = "2" ]; then
  # Hot update: a config change published mid-run must appear in actuator/env
  # after a refresh. We check the config centre returns the NEW marker directly;
  # the app-side refresh is asserted via /actuator/refresh + env when available.
  new_marker="${MARKER}-hot"
  content=$(printf 'compat:\n  marker: %s\n  owner: batata-compat\n' "$new_marker")
  upd=$(http -X POST "${REGISTRY_URL}${CONFIG_PATH}" \
    --data-urlencode "dataId=gateway-server-dev.yaml" \
    --data-urlencode "${GROUP_KEY}=${GROUP}" \
    --data-urlencode "namespaceId=${NS}" \
    --data-urlencode "content=${content}" \
    --data-urlencode "type=yaml" || true)
  # Config publish can be visible slightly later than the write acknowledgement;
  # poll the registry before declaring a hot-update failure.
  served=0
  for i in $(seq 1 30); do
    got=$(http "${REGISTRY_URL}${CONFIG_PATH}" \
      --get --data-urlencode "dataId=gateway-server-dev.yaml" \
      --data-urlencode "${GROUP_KEY}=${GROUP}" \
      --data-urlencode "namespaceId=${NS}" || true)
    if printf '%s' "$got" | grep -q "$new_marker"; then
      served=1
      break
    fi
    sleep 2
  done
  if [ "$served" = "1" ]; then
    record "config.hot_update" 1 "registry serves ${new_marker} after ${i}x2s"
  else
    record "config.hot_update" 0 "publish=[$(printf '%s' "$upd" | head -c 120)] get=[$(printf '%s' "$got" | head -c 160)]"
  fi
  ref=$(http -X POST "${GW_URL}/actuator/refresh" || true)
  # SCA config listeners refresh asynchronously; /actuator/refresh often returns
  # `{}` because the listener already applied the change. Poll the observable
  # endpoint instead of asserting on a single immediate read.
  refreshed=0
  for i in $(seq 1 30); do
    marker_value=$(env_marker)
    if [ "$marker_value" = "$new_marker" ]; then
      refreshed=1
      break
    fi
    sleep 2
  done
  if [ "$refreshed" = "1" ]; then
    record "config.client_refresh" 1 "gateway compat.marker=${new_marker} after ${i}x2s"
  else
    record "config.client_refresh" 0 "marker=${marker_value:-<missing>}, expected ${new_marker} (refresh bytes=${#ref})"
  fi

  # Gray routing dependency: metadata.version registered on system-server.
  instances=$(reg_instances system-server)
  if printf '%s' "$instances" | grep -q 'metadata'; then
    record "gray.metadata" 1 "system-server instance carries metadata"
  else
    record "gray.metadata" 0 "no metadata in instance list: $(printf '%s' "$instances" | head -c 160)"
  fi
  # version header must still route successfully (GrayLoadBalancer filters).
  lg=$(http -X POST "${GW_URL}/admin-api/system/auth/login" \
    -H 'Content-Type: application/json' -H 'version: v1' \
    -H "tenant-id: ${TENANT_ID}" \
    -d '{"username":"admin","password":"admin123"}' || true)
  if printf '%s' "$lg" | grep -q 'accessToken'; then
    record "gray.version_header" 1 "login with version=v1 header succeeded"
  else
    record "gray.version_header" 0 "response: $(printf '%s' "$lg" | head -c 160)"
  fi
fi

echo "PROBE_SUMMARY phase=${PHASE} kind=${KIND} fails=${FAILS}"
[ "$FAILS" -eq 0 ]
