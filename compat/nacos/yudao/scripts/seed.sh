#!/usr/bin/env bash
# Publish the yudao Nacos config Data IDs into the running registry.
# Must run AFTER the registry is healthy and BEFORE the yudao services start,
# so `spring.config.import: optional:nacos:<app>-dev.yaml` actually loads them.
#
# Usage: seed.sh <run_dir> <marker>
set -euo pipefail
RUN_DIR="${1:?run dir}"
MARKER="${2:-v1}"
cd "$RUN_DIR"

REGISTRY_URL="http://127.0.0.1:${REGISTRY_PORT:-18848}"
# Nacos 3.2+ removed legacy v1/v2 Admin APIs from the main distribution.
# baseline-330 therefore seeds through the v3 Admin plane; all other combos
# keep the v2 path so the canonical A/B evidence is unchanged.
REGISTRY_API="${REGISTRY_API:-admin-v2}"
if [ "$REGISTRY_API" = "admin-v3" ]; then
  CONFIG_PATH="/nacos/v3/admin/cs/config"
  GROUP_KEY="groupName"
else
  CONFIG_PATH="/nacos/v2/cs/config"
  GROUP_KEY="group"
fi
# bash 3.2 (macOS default) treats "${arr[@]}" on an empty array as unbound
# under `set -u`; only build the auth flag list when a token is present.
AUTH_FLAGS=()
if [ -n "${REGISTRY_TOKEN:-}" ]; then
  AUTH_FLAGS=(-H "Authorization: Bearer ${REGISTRY_TOKEN}")
fi
auth_curl() {
  if [ "${#AUTH_FLAGS[@]}" -gt 0 ]; then
    curl "$@" "${AUTH_FLAGS[@]}"
  else
    curl "$@"
  fi
}

# The three apps that this compat stack actually runs.
for app in gateway-server system-server infra-server; do
  id="${app}-dev.yaml"
  # Marker is a benign custom property; actuator /actuator/env exposes it,
  # proving the config travelled through the registry's config centre.
  content=$(printf 'compat:\n  marker: %s\n  owner: batata-compat\n' "$MARKER")
  code=$(auth_curl -s -o /tmp/seed_resp_"$$" -w '%{http_code}' --noproxy '*' \
    -X POST "${REGISTRY_URL}${CONFIG_PATH}" \
    --data-urlencode "dataId=${id}" \
    --data-urlencode "${GROUP_KEY}=${REGISTRY_GROUP:-DEFAULT_GROUP}" \
    --data-urlencode "namespaceId=${REGISTRY_NS:-public}" \
    --data-urlencode "content=${content}" \
    --data-urlencode "type=yaml" || echo 000)
  body=$(cat /tmp/seed_resp_"$$" 2>/dev/null || true)
  rm -f /tmp/seed_resp_"$$"
  echo "seed ${id}: HTTP ${code} ${body}"
  # Nacos v2 publish returns either `true` or a JSON {data:...}; both are 200.
  if [ "$code" != "200" ] && [ "$code" != "201" ]; then
    echo "SEED FAILED for ${id}" >&2
    exit 1
  fi
done

# Also seed a shared config to exercise optional:nacos extension imports if any.
echo "SEED_OK marker=${MARKER}"
