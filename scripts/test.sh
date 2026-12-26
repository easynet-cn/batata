#!/usr/bin/env bash
# ==============================================================================
# Unified test entry point for Batata.
#
# Consolidates the previous standalone test launchers (test-cluster.sh,
# test-separation.sh, run_console_tests.sh, run_sdk_matrix.sh,
# verify_apollo_live.sh, run_all_tests.sh) and the Apollo embedded E2E
# (test_apollo_embedded.sh, now inline in `apollo`) behind a
# single Nacos-style subcommand interface.
#
# Subcommands:
#   separation [main_url] [console_url]   Console/Server route separation test
#   apollo [--live]                       Apollo plugin live verification
#                                          (--live: against container :8080;
#                                           default: embedded plugin :18080)
#   sdk [--quick|--matrix]            SDK compatibility tests: Consul Go,
#                                     Nacos Java, Nacos Go, Apollo Java, the
#                                     three batata Rust suites (batata-client,
#                                     batata-consul-client, batata-maintainer)
#                                     plus two non-SDK protocol/wire suites
#                                     (java: Nacos+Apollo; consul protocol)
#                                          default --quick
#   console [mode]                        Console datasource E2E (delegates to
#                                          test_standalone_embedded.sh etc.)
#                                          mode: standalone-embedded |
#                                                standalone-externaldb |
#                                                cluster-externaldb |
#                                                cluster-embedded | all
#   all [level] [--skip-build]            Full suite (level: quick|standard|
#                                          full|sdk, default quick)
#
# Environment variables consumed by the underlying scripts are unchanged.
# ==============================================================================

set -euo pipefail
cd "$(dirname "$0")/.."

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
PROJECT_ROOT="$ROOT"

source "${SCRIPT_DIR}/test_utils.sh"
source "${SCRIPT_DIR}/cluster_lib.sh"
source "${SCRIPT_DIR}/sdk_run_lib.sh"
source "${SCRIPT_DIR}/sdk_port_guard.sh"

# ---------------------------------------------------------------------------
# separation: Console/Server route separation test
# ---------------------------------------------------------------------------
cmd_separation() {
    MAIN_URL="${1:-http://127.0.0.1:8848}"
    CONSOLE_URL="${2:-http://127.0.0.1:8081}"

    PASS=0
    FAIL=0

    check() {
        local label="$1"
        local expected="$2"
        local actual="$3"

        if [ "$actual" = "$expected" ]; then
            echo "  PASS: ${label} (HTTP ${actual})"
            PASS=$((PASS + 1))
        else
            echo "  FAIL: ${label} (expected HTTP ${expected}, got HTTP ${actual})"
            FAIL=$((FAIL + 1))
        fi
    }

    echo "============================================="
    echo "Console/Server Route Separation Test"
    echo "Main: ${MAIN_URL}  Console: ${CONSOLE_URL}"
    echo "============================================="

    echo ""
    echo "[Console Server - V2 console routes (should be available)]"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${CONSOLE_URL}/v2/console/health/liveness")
    check "V2 console health/liveness" "200" "$CODE"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${CONSOLE_URL}/v2/console/health/readiness")
    check "V2 console health/readiness" "200" "$CODE"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${CONSOLE_URL}/v2/console/namespace/list")
    if [ "$CODE" = "200" ] || [ "$CODE" = "403" ]; then
        echo "  PASS: V2 console namespace/list (HTTP ${CODE}, route exists)"
        PASS=$((PASS + 1))
    else
        echo "  FAIL: V2 console namespace/list (expected 200 or 403, got HTTP ${CODE})"
        FAIL=$((FAIL + 1))
    fi

    echo ""
    echo "[Console Server - V3 console routes (should be available)]"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${CONSOLE_URL}/v3/console/health/liveness")
    check "V3 console health/liveness" "200" "$CODE"

    echo ""
    echo "[Console Server - V2 Open API routes (should NOT be available)]"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${CONSOLE_URL}/v2/cs/config")
    check "V2 cs/config on Console" "404" "$CODE"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${CONSOLE_URL}/v2/ns/instance/list")
    check "V2 ns/instance/list on Console" "404" "$CODE"

    echo ""
    echo "[Console Server - V3 Admin routes (should NOT be available)]"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${CONSOLE_URL}/v3/admin/core/cluster/node/self")
    check "V3 admin cluster on Console" "404" "$CODE"

    echo ""
    echo "[Main Server - V2 console routes (should NOT be available)]"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${MAIN_URL}/nacos/v2/console/namespace/list")
    check "V2 console namespace/list on Main" "404" "$CODE"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${MAIN_URL}/nacos/v2/console/health/liveness")
    check "V2 console health/liveness on Main" "404" "$CODE"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${MAIN_URL}/nacos/v2/console/health/readiness")
    check "V2 console health/readiness on Main" "404" "$CODE"

    echo ""
    echo "[Main Server - V2 Open API routes (should be available)]"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${MAIN_URL}/nacos/v2/cs/config")
    if [ "$CODE" = "400" ] || [ "$CODE" = "403" ]; then
        echo "  PASS: V2 cs/config on Main (HTTP ${CODE}, route exists)"
        PASS=$((PASS + 1))
    else
        echo "  FAIL: V2 cs/config on Main (expected 400 or 403, got HTTP ${CODE})"
        FAIL=$((FAIL + 1))
    fi
    CODE=$(curl -s -o /dev/null -w "%{http_code}" "${MAIN_URL}/nacos/v2/core/cluster/node/self")
    if [ "$CODE" = "200" ] || [ "$CODE" = "403" ]; then
        echo "  PASS: V2 core/cluster on Main (HTTP ${CODE}, route exists)"
        PASS=$((PASS + 1))
    else
        echo "  FAIL: V2 core/cluster on Main (expected 200 or 403, got HTTP ${CODE})"
        FAIL=$((FAIL + 1))
    fi

    echo ""
    echo "[Auth endpoints (should be on BOTH servers)]"
    CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "${MAIN_URL}/nacos/v3/auth/user/login" -d "username=x&password=x")
    if [ "$CODE" != "404" ]; then
        echo "  PASS: Auth login on Main (HTTP ${CODE}, route exists)"
        PASS=$((PASS + 1))
    else
        echo "  FAIL: Auth login on Main (got 404, route missing)"
        FAIL=$((FAIL + 1))
    fi
    CODE=$(curl -s -o /dev/null -w "%{http_code}" -X POST "${CONSOLE_URL}/v3/auth/user/login" -d "username=x&password=x")
    if [ "$CODE" != "404" ]; then
        echo "  PASS: Auth login on Console (HTTP ${CODE}, route exists)"
        PASS=$((PASS + 1))
    else
        echo "  FAIL: Auth login on Console (got 404, route missing)"
        FAIL=$((FAIL + 1))
    fi

    echo ""
    echo "============================================="
    echo "Results: ${PASS} passed, ${FAIL} failed"
    echo "============================================="
    [ "$FAIL" -gt 0 ] && return 1 || return 0
}

# ---------------------------------------------------------------------------
# apollo: Apollo plugin live verification (parameterized live/embedded)
# ---------------------------------------------------------------------------
cmd_apollo() {
    local LIVE=0
    for a in "$@"; do
        case "$a" in
            --live) LIVE=1 ;;
        esac
    done

    local BASE DEFAULT_SKIP
    if [ "$LIVE" = 1 ]; then
        BASE="${APOLLO_BASE:-http://127.0.0.1:8080}"
        DEFAULT_SKIP=0
    else
        BASE="${APOLLO_BASE:-http://127.0.0.1:${APOLLO_PORT:-18080}}"
        DEFAULT_SKIP=1
    fi
    SKIP_RESTART="${SKIP_RESTART:-$DEFAULT_SKIP}"

    PASS=0; FAIL=0
    ok()   { PASS=$((PASS+1)); echo "  ✓ $1"; }
    bad()  { FAIL=$((FAIL+1)); echo "  ✗ $1"; }
    check(){ if [ "$1" = "$2" ]; then ok "$3"; else bad "$3 (expected=$1 got=$2)"; fi }

    APP="live-app-$(date +%s)"
    NS="live-ns"

    echo "==> setup: app / namespace / item / release"
    curl -s -o /dev/null -X POST "$BASE/openapi/v1/apps" -H 'Content-Type: application/json' \
        -d "{\"app\":{\"appId\":\"$APP\",\"name\":\"Live-$APP\",\"orgId\":\"TEST_ORG\",\"orgName\":\"Test Org\",\"ownerName\":\"t\",\"ownerEmail\":\"t@t\",\"dataChangeCreatedBy\":\"t\"},\"admins\":[\"t\"],\"assignAppRoleToSelf\":true}"

    CODE=$(curl -s -o /dev/null -w '%{http_code}' -X POST "$BASE/apps/$APP/appnamespaces" -H 'Content-Type: application/json' \
        -d "{\"name\":\"$NS\",\"appId\":\"$APP\",\"format\":\"properties\",\"isPublic\":false,\"comment\":\"live\",\"dataChangeCreatedBy\":\"t\"}")
    check 200 "$CODE" "create namespace"

    CODE=$(curl -s -o /dev/null -w '%{http_code}' -X POST "$BASE/apps/$APP/clusters/default/namespaces/$NS/items" -H 'Content-Type: application/json' \
        -d "{\"key\":\"k1\",\"value\":\"v1\",\"comment\":\"c\",\"dataChangeCreatedBy\":\"t\"}")
    check 200 "$CODE" "create item"

    CODE=$(curl -s -o /dev/null -w '%{http_code}' -X POST "$BASE/apps/$APP/clusters/default/namespaces/$NS/releases?operator=t" -H 'Content-Type: application/json' \
        -d "{\"releaseTitle\":\"r1\",\"releaseComment\":\"\",\"releasedBy\":\"t\",\"emergencyPublish\":false}")
    check 200 "$CODE" "publish r1"

    echo "==> B1 metaservice (database discovery + self fallback)"
    BODY=$(curl -s "$BASE/services/config")
    echo "$BODY" | grep -q "apollo-configservice" && ok "services/config lists configservice" || bad "services/config: $BODY"

    echo "==> CFGSVC-001 fetch"
    V=$(curl -s "$BASE/configs/$APP/default/$NS" | python3 -c 'import sys,json;d=json.load(sys.stdin);print(d["configurations"]["k1"])')
    check v1 "$V" "config fetch returns k1=v1"
    R value=$(curl -s "$BASE/configs/$APP/default/$NS" | python3 -c 'import sys,json;print(json.load(sys.stdin)["releaseKey"])')

    echo "==> LONGPOL-001: hold then wake on publish"
    ( sleep 1; curl -s -o /dev/null -X POST "$BASE/apps/$APP/clusters/default/namespaces/$NS/items" -H 'Content-Type: application/json' \
        -d "{\"key\":\"k1\",\"value\":\"v2\",\"dataChangeCreatedBy\":\"t\",\"dataChangeLastModifiedBy\":\"t\"}";
      curl -s -o /dev/null -X POST "$BASE/apps/$APP/clusters/default/namespaces/$NS/releases?operator=t" -H 'Content-Type: application/json' \
        -d "{\"releaseTitle\":\"r2\",\"releasedBy\":\"t\",\"emergencyPublish\":false}" ) &
    START=$(date +%s)
    NOTIF=$(curl -s --max-time 70 "$BASE/notifications/v2?appId=$APP&cluster=default&notifications=%5B%7B%22namespaceName%22%3A%22$NS%22%2C%22notificationId%22%3A0%7D%5D")
    ELAPSED=$(( $(date +%s) - START ))
    wait %2 2>/dev/null
    echo "$NOTIF" | grep -q "$NS" && ok "long-poll woken on publish (${ELAPSED}s)" || bad "no notification: $NOTIF"

    echo "==> restart-recovery: id must keep growing across restart"
    ID_BEFORE=$(echo "$NOTIF" | python3 -c 'import sys,json;print(json.load(sys.stdin)[0]["notificationId"])' 2>/dev/null || echo 0)
    if [ "${SKIP_RESTART:-0}" = "1" ]; then
        echo "  (skip: SKIP_RESTART=1)"
    else
        podman restart batata >/dev/null 2>&1 || true
        for i in $(seq 1 30); do curl -sf -o /dev/null "$BASE/services/config" && break; sleep 2; done
    fi
    curl -s -o /dev/null -X POST "$BASE/apps/$APP/clusters/default/namespaces/$NS/items" -H 'Content-Type: application/json' \
        -d "{\"key\":\"k1\",\"value\":\"v3\",\"dataChangeCreatedBy\":\"t\",\"dataChangeLastModifiedBy\":\"t\"}"
    curl -s -o /dev/null -X POST "$BASE/apps/$APP/clusters/default/namespaces/$NS/releases?operator=t" -H 'Content-Type: application/json' \
        -d "{\"releaseTitle\":\"r3\",\"releasedBy\":\"t\",\"emergencyPublish\":false}"
    sleep 2
    ID_AFTER=$(curl -s --max-time 10 "$BASE/notifications/v2?appId=$APP&cluster=default&notifications=%5B%7B%22namespaceName%22%3A%22$NS%22%2C%22notificationId%22%3A$ID_BEFORE%7D%5D" \
        | python3 -c 'import sys,json;print(json.load(sys.stdin)[0]["notificationId"])' 2>/dev/null || echo 0)
    [ "$ID_AFTER" -gt "$ID_BEFORE" ] && ok "notificationId monotonic across restart ($ID_BEFORE → $ID_AFTER)" || bad "id not monotonic: before=$ID_BEFORE after=$ID_AFTER"

    echo "==> CFGSVC-007 AccessKey enforcement"
    SECRET=$(curl -s -X POST "$BASE/openapi/v1/apps/$APP/accesskeys" -H 'Content-Type: application/json' -d '{"createdBy":"t"}' \
        | python3 -c 'import sys,json;print(json.load(sys.stdin)["secret"])')
    TS=$(($(date +%s)*1000))
    PATHQ="/configs/$APP/default/$NS"
    SIG=$(python3 -c "
import hmac,hashlib,base64,sys
secret=sys.argv[1]; ts=sys.argv[2]; p=sys.argv[3]
mac=hmac.new(secret.encode(), f'{ts}\n{p}'.encode(), hashlib.sha1).digest()
print(base64.b64encode(mac).decode())" "$SECRET" "$TS" "$PATHQ")

    CODE=$(curl -s -o /dev/null -w '%{http_code}' "$BASE$PATHQ")
    check 401 "$CODE" "unsigned request REJECTED once key enabled"
    CODE=$(curl -s -o /dev/null -w '%{http_code}' -H "Authorization: Apollo $APP:$SIG" -H "Timestamp: $TS" "$BASE$PATHQ")
    check 200 "$CODE" "signed request accepted"

    echo ""
    echo "==> RESULT: PASS=$PASS FAIL=$FAIL"
    [ "$FAIL" = "0" ] && return 0 || return 1
}

# ---------------------------------------------------------------------------
# sdk --quick: quick SDK test against a locally started cluster
# ---------------------------------------------------------------------------
cmd_sdk_quick() {
    # Configuration
    if [ "${RELEASE:-}" = "1" ]; then
        BINARY="./target/release/batata-server"
        [ "${BUILD:-}" = "1" ] && cargo build --release -p batata-server
    else
        BINARY="./target/debug/batata-server"
        [ "${BUILD:-}" = "1" ] && cargo build -p batata-server
    fi

    RED='\033[0;31m'; GREEN='\033[0;32m'; BOLD='\033[1m'; NC='\033[0m'

    SUITE="${1:-all}"
    FILTER="${2:-}"

    # --- Targeted tracing -------------------------------------------------
    # init_logging() uses EnvFilter::try_from_default_env(), so RUST_LOG is a
    # ready-made per-module switch. For consul (and all) we bump the consul
    # plugin + healthcheck reactor to debug, so the check registration ->
    # reactor execution -> query path is fully visible without an OTEL backend.
    if [ "${SUITE}" = "consul" ] || [ "${SUITE}" = "all" ]; then
        export RUST_LOG="${RUST_LOG:-info},batata_plugin_consul=debug,batata_naming::healthcheck=debug,batata_naming=debug"
    fi

    # --- Start backend ----------------------------------------------------
    # SDK_MODE=standalone -> single node (fast verify); default cluster (full
    # suite, incl. peering/raft cases). Both enable consul + apollo.
    MODE="${SDK_MODE:-cluster}"
    if [ "${NO_RESTART:-}" != "1" ]; then
        # Kill any leftover batata-server so we don't collide on shared ports
        # (e.g. a previous cluster run still holding 8848/8081/8500).
        #
        # SIGTERM starts a *graceful* shutdown: the HTTP listeners stop first
        # (Phase 12) and the process then drains for up to 30s. The port sweep
        # below therefore finds nothing to kill while the old process is still
        # alive and still holding the embedded RocksDB LOCK file. The next
        # server then dies with "While lock file: .../LOCK: Resource
        # temporarily unavailable" and every SDK case fails as
        # "No available server" -- which reads as a product regression.
        # Wait for the process to actually exit, then SIGKILL whatever is left.
        pkill -f batata-server 2>/dev/null || true
        for _ in $(seq 1 40); do
            pgrep -f batata-server >/dev/null 2>&1 || break
            sleep 1
        done
        pkill -9 -f batata-server 2>/dev/null || true
        sleep 1
        # Single source of truth: SDK_PORT_LIST in sdk_port_guard.sh already
        # owns every listener the SDK matrix can bind, including 8502 (Consul
        # Connect xDS), 8082 and 8083. The hardcoded copy that used to live
        # here drifted and left a stale xDS listener alive, so a fresh batata
        # bind failed with "Address already in use".
        sdk_ports_clear
        sleep 1
        if [ "${MODE}" = "standalone" ]; then
            echo -e "${BOLD}Starting standalone node ($(basename $BINARY)) with consul+apollo...${NC}"
            # startup.sh's standalone branch does NOT read CONSUL_ENABLED/
            # APOLLO_ENABLED; rely on BATATA_PLUGIN_*_ENABLED env overrides.
            BATATA_PLUGIN_CONSUL_ENABLED=true BATATA_PLUGIN_APOLLO_ENABLED=true \
                BINARY="$BINARY" "${SCRIPT_DIR}/startup.sh" -m standalone 2>&1 | grep "ready\|ERROR" || true
            LOG_SOURCES=("${ROOT}/logs/startup.log")
        else
            echo -e "${BOLD}Starting cluster ($(basename $BINARY))...${NC}"
            BINARY="$BINARY" CONSUL_ENABLED=true APOLLO_ENABLED=true "${SCRIPT_DIR}/startup.sh" cluster 2>&1 | grep "ready\|ERROR" || true
            LOG_SOURCES=("${ROOT}/logs/node1" "${ROOT}/logs/node2" "${ROOT}/logs/node3")
        fi

        # --- Preflight: is the backend actually answering? ----------------
        # A server that died during startup (RocksDB LOCK contention is the
        # usual cause) leaves every SDK case failing with "No available
        # server" after ~20 minutes of retries, which reads as a product
        # regression instead of a broken fixture. Fail fast, and say why.
        local code=000 ready=0
        for _ in $(seq 1 60); do
            code=$(curl -s --noproxy '*' --max-time 3 -o /dev/null -w '%{http_code}' \
                -X POST "http://127.0.0.1:8848/nacos/v3/auth/user/login" \
                -d "username=preflight&password=preflight" 2>/dev/null || echo 000)
            if [ "$code" != "000" ] && [ "$code" != "404" ]; then
                ready=1
                break
            fi
            sleep 1
        done
        if [ "$ready" != "1" ]; then
            echo -e "${RED}Backend never answered on 127.0.0.1:8848 (last HTTP code: ${code}).${NC}"
            echo -e "${RED}Check ${LOG_SOURCES[*]} before treating this as a product failure.${NC}"
            return 1
        fi
    fi

    # --- Bootstrap the admin user -----------------------------------------
    # startup.sh only seeds nacos/nacos in the *cluster* branch. Standalone
    # leaves the store empty, and then every authenticated SDK case fails on
    # login — which reads as a product bug rather than a missing fixture.
    # init-admin.sh is idempotent (creating an existing user is a no-op), and
    # it also proves the server is actually answering before we run anything.
    if [ "${NO_RESTART:-}" != "1" ]; then
        log_info "Initializing admin user nacos/nacos"
        bash "${SCRIPT_DIR}/init-admin.sh" nacos nacos "http://127.0.0.1:8848" 2>&1 \
            | sed 's/^/    [init-admin] /' || true
    fi

    run_consul() {
        echo -e "\n${BOLD}=== Consul Go Tests ===${NC}"
        sdk_run_consul "$FILTER" 2>&1 | grep -v "^{" | tee /tmp/test-${MODE}-consul.txt | grep -E "^---|PASS|FAIL"
        local pass=$(grep -c '^--- PASS' /tmp/test-${MODE}-consul.txt 2>/dev/null || echo 0)
        local fail=$(grep -c '^--- FAIL' /tmp/test-${MODE}-consul.txt 2>/dev/null || echo 0)
        echo -e "\n${BOLD}Consul: ${GREEN}${pass} PASS${NC} ${RED}${fail} FAIL${NC}"
    }

    run_batata() {
        echo -e "\n${BOLD}=== Nacos Java SDK Tests ===${NC}"
        sdk_run_nacos "$FILTER" 2>&1 | tee /tmp/test-${MODE}-nacos.txt | grep "Tests run:" | grep -v " -- in " | tail -1
    }

    run_nacos_go() {
        echo -e "\n${BOLD}=== Nacos Go SDK Tests ===${NC}"
        sdk_run_nacos_go "$FILTER" 2>&1 | grep -v "^{" | tee /tmp/test-${MODE}-nacos-go.txt | grep -E "^---|PASS|FAIL"
        local pass=$(grep -c '^--- PASS' /tmp/test-${MODE}-nacos-go.txt 2>/dev/null || echo 0)
        local fail=$(grep -c '^--- FAIL' /tmp/test-${MODE}-nacos-go.txt 2>/dev/null || echo 0)
        echo -e "\n${BOLD}Nacos Go: ${GREEN}${pass} PASS${NC} ${RED}${fail} FAIL${NC}"
    }

    run_apollo() {
        echo -e "\n${BOLD}=== Apollo Java SDK Tests ===${NC}"
        APOLLO_META="http://127.0.0.1:18080" sdk_run_apollo "$FILTER" 2>&1 | tee /tmp/test-${MODE}-apollo.txt | grep "Tests run:" | grep -v " -- in " | tail -1
    }

    run_java_protocol() {
        echo -e "\n${BOLD}=== Java protocol/wire Tests (non-SDK) ===${NC}"
        APOLLO_META="http://127.0.0.1:18080" sdk_run_java_protocol "$FILTER" 2>&1 | tee /tmp/test-${MODE}-java-protocol.txt | grep "Tests run:" | grep -v " -- in " | tail -1
    }

    run_consul_protocol() {
        echo -e "\n${BOLD}=== Consul protocol/wire Tests (non-SDK) ===${NC}"
        sdk_run_consul_protocol "$FILTER" 2>&1 | tee /tmp/test-${MODE}-consul-protocol.txt | grep -E "^---|PASS|FAIL" | tail -20
    }

    run_batata_sdk() {
        echo -e "\n${BOLD}=== batata-client SDK Tests (Rust) ===${NC}"
        sdk_run_batata_client "$FILTER" 2>&1 | tee /tmp/test-${MODE}-batata-client.txt | grep -E "^test result:|error\[|panicked" | tail -20
    }

    run_batata_consul_sdk() {
        echo -e "\n${BOLD}=== batata-consul-client SDK Tests (Rust) ===${NC}"
        sdk_run_batata_consul_client "$FILTER" 2>&1 | tee /tmp/test-${MODE}-batata-consul.txt | grep -E "^test result:|error\[|panicked" | tail -20
    }

    run_batata_maintainer_sdk() {
        echo -e "\n${BOLD}=== batata-maintainer SDK Tests (Rust) ===${NC}"
        sdk_run_batata_maintainer "$FILTER" 2>&1 | tee /tmp/test-${MODE}-batata-maintainer.txt | grep -E "^test result:|error\[|panicked" | tail -20
    }

    # Run the suite without errexit: a test failure must not abort before we
    # archive the server logs (and the standalone/cluster start above already
    # backgrounded the server regardless).
    local suite_rc=0
    set +e
    case "$SUITE" in
        consul)  run_consul ;;
        nacos)   run_batata ;;
        nacos-go) run_nacos_go ;;
        apollo)  run_apollo ;;
        java-protocol)   run_java_protocol ;;
        consul-protocol) run_consul_protocol ;;
        protocol) run_java_protocol; run_consul_protocol ;;
        batata)       run_batata_sdk ;;
        consul-rs)    run_batata_consul_sdk ;;
        maintainer)   run_batata_maintainer_sdk ;;
        rust)         run_batata_sdk; run_batata_consul_sdk; run_batata_maintainer_sdk ;;
        all)     run_consul; run_batata; run_nacos_go; run_apollo; run_java_protocol; run_consul_protocol \
                 ; if [ "${SDK_RUN_RUST:-1}" = "1" ]; then run_batata_sdk; run_batata_consul_sdk; run_batata_maintainer_sdk; fi ;;
        *)       echo "Usage: $0 sdk --quick {all|consul|nacos|nacos-go|apollo|protocol|java-protocol|consul-protocol|batata|consul-rs|maintainer|rust} [filter]"; suite_rc=1 ;;
    esac
    suite_rc=$?
    set -e

    # --- Archive server logs (avoid per-run overwrite, ease post-mortem) --
    local ts=$(date +%Y%m%d-%H%M%S)
    local arc="/tmp/sdk-${MODE}-${SUITE}-server-${ts}.log"
    : > "$arc"
    for src in "${LOG_SOURCES[@]:-}"; do
        [ -e "$src" ] || continue
        if [ -f "$src" ]; then
            { echo "===== $src ====="; cat "$src"; } >> "$arc"
        elif [ -d "$src" ]; then
            for f in "$src"/*.log "$src"/stdout.log; do
                [ -f "$f" ] || continue
                { echo "===== $f ====="; cat "$f"; } >> "$arc"
            done
        fi
    done
    echo -e "${BOLD}Server logs archived to: ${arc}${NC}"

    echo -e "\n${BOLD}Done.${NC}"
    return $suite_rc
}

# ---------------------------------------------------------------------------
# sdk --matrix: full SDK compatibility matrix (2 modes x 3 stores)
# ---------------------------------------------------------------------------
cmd_sdk_matrix() {
    # Auto-detect JAVA_HOME if not set (required for Nacos Java SDK tests)
    if [ -z "${JAVA_HOME:-}" ]; then
        if [ -x /usr/libexec/java_home ]; then
            export JAVA_HOME="$(/usr/libexec/java_home 2>/dev/null)" || true
        elif command -v javac &>/dev/null; then
            export JAVA_HOME="$(dirname "$(dirname "$(readlink -f "$(which javac)")")")"
        fi
    fi
    if [ -n "${JAVA_HOME:-}" ]; then
        export PATH="${JAVA_HOME}/bin:${PATH}"
    fi

    BINARY="${ROOT}/target/release/batata-server"
    BUILD=true
    ONLY=()
    SKIP=()
    SUITES=()
    RUN_STANDALONE=false
    RUN_CLUSTER=false
    DEFAULT_RUN=false

    for arg in "$@"; do
        case "$arg" in
            --no-build) BUILD=false ;;
            --help|-h)
                sed -n '5,24p' "$0" | grep -E '^#   ' | sed 's/^#   //'
                echo
                echo "组合名: standalone-rock standalone-mysql standalone-postgres cluster-rock cluster-mysql cluster-postgres"
                echo "套件名: --suites=consul-go --suites=consul-protocol (可重复，限定插件范围)"
                return 0 ;;
            --standalone) RUN_STANDALONE=true ;;
            --cluster) RUN_CLUSTER=true ;;
            --only=*)  ONLY+=("${arg#*=}") ;;
            --skip=*)  SKIP+=("${arg#*=}") ;;
            --suites=*) SUITES+=("${arg#*=}") ;;
            *) echo "未知参数: $arg"; return 1 ;;
        esac
    done
    [ "$RUN_STANDALONE" = false ] && [ "$RUN_CLUSTER" = false ] && DEFAULT_RUN=true

    declare -a COMBOS=( )
    if [ "$RUN_STANDALONE" = true ] || [ "$DEFAULT_RUN" = true ]; then
        COMBOS+=(standalone-rock standalone-mysql standalone-postgres)
    fi
    if [ "$RUN_CLUSTER" = true ] || [ "$DEFAULT_RUN" = true ]; then
        COMBOS+=(cluster-rock cluster-mysql cluster-postgres)
    fi
    [ "${#ONLY[@]}" -gt 0 ] && COMBOS=("${ONLY[@]}")

    RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[0;33m'; CYAN='\033[0;36m'; NC='\033[0m'
    log()  { echo -e "${CYAN}[MATRIX]${NC} $*"; }
    ok()   { echo -e "${GREEN}[OK]${NC} $*"; }
    fail() { echo -e "${RED}[FAIL]${NC} $*"; }
    warn() { echo -e "${YELLOW}[WARN]${NC} $*"; }
    # --- External DB access -------------------------------------------------
    # Prefer a local client over `podman exec`: exec talks to the Podman VM over
    # SSH and fails with "open ~/.ssh/known_hosts: operation not permitted"
    # wherever that path is not readable, while the forwarded port is always
    # reachable. Fall back to exec when no client is installed.
    db_exec() { # platform sql...
        local platform="$1"; shift
        case "$platform" in
            mysql)
                if command -v mysql >/dev/null 2>&1; then
                    mysql -h 127.0.0.1 -P 3306 -uroot -pdevterry --protocol=TCP "$@" 2>/dev/null
                else
                    podman exec mysql mysql -uroot -pdevterry "$@"
                fi ;;
            postgres)
                if command -v psql >/dev/null 2>&1; then
                    PGPASSWORD=devterry psql -h 127.0.0.1 -p 5432 -U postgres "$@" 2>/dev/null
                else
                    podman exec postgres psql -U postgres "$@"
                fi ;;
        esac
    }

    db_reachable() { # platform
        local platform="$1"
        case "$platform" in
            mysql)    db_exec mysql    -e "SELECT 1;" >/dev/null 2>&1 ;;
            postgres) db_exec postgres -c "SELECT 1;" >/dev/null 2>&1 ;;
        esac
    }

    # Fail fast when the external stores are down. Without this each affected
    # combo burns a full startup timeout before reporting "connection refused",
    # and the matrix looks like a product regression rather than a missing
    # dependency.
    preflight_dbs() {
        local needed=() p combo
        for combo in "${COMBOS[@]}"; do
            case "$combo" in
                *-mysql)    p=mysql ;;
                *-postgres) p=postgres ;;
                *)          continue ;;
            esac
            case " ${needed[*]:-} " in *" $p "*) ;; *) needed+=("$p") ;; esac
        done
        [ "${#needed[@]}" -eq 0 ] && return 0

        log "环境检测：确认外部数据库可连接"
        local missing=()
        for p in "${needed[@]}"; do
            if db_reachable "$p"; then
                ok "$p 可连接"
            else
                fail "$p 不可连接"
                missing+=("$p")
            fi
        done
        if [ "${#missing[@]}" -gt 0 ]; then
            warn "缺失数据库：${missing[*]}"
            warn "启动容器：  bash scripts/podman.sh up mysql postgres"
            warn "连接串在 recreate_db()/run_combo() 中，需与你的环境一致"
            return 1
        fi
        return 0
    }

    preflight_dbs || return 1

    sdk_wait_for_server() { # url timeout_secs
        local url="$1" timeout="${2:-120}" waited=0
        while [ "$waited" -lt "$timeout" ]; do
            code=$(curl -s -o /dev/null -w '%{http_code}' "$url" 2>/dev/null || echo 000)
            [ "$code" = "200" ] && return 0
            sleep 2; waited=$((waited+2))
        done
        return 1
    }

    # Every cluster node must pass liveness. The old gate only probed node1,
    # which let a cluster with a dead node2/3 proceed until the raft wait
    # failed 60s later with no node3 logs left to inspect.
    sdk_wait_for_all_nodes() { # timeout_secs
        local timeout="${1:-120}" waited=0 port code ok
        while [ "$waited" -lt "$timeout" ]; do
            ok=1
            for port in "${CLUSTER_NODE_PORTS[@]}"; do
                code=$(curl -s -o /dev/null -w '%{http_code}' --noproxy '*' --max-time 2 \
                    "http://127.0.0.1:${port}${LIVENESS_PATH}" 2>/dev/null || echo 000)
                if [ "$code" != "200" ]; then ok=0; break; fi
            done
            [ "$ok" = "1" ] && return 0
            sleep 2; waited=$((waited+2))
        done
        return 1
    }

    # Wait until the Raft leader is elected and known to EVERY cluster node.
    # A fixed `sleep 8` raced with the election timeout: SDK writes landing in the
    # leaderless window were forwarded with `has to forward request to: None` and
    # failed with code=30000. Poll the additive raftReady field on /admin/core/state
    # instead, so suites only start once writes can actually be forwarded.
    sdk_wait_for_raft_ready() { # timeout_secs
        local timeout="${1:-60}" waited=0 port body ok idx
        while [ "$waited" -lt "$timeout" ]; do
            ok=1
            for idx in 0 1 2; do
                port="${CLUSTER_NODE_PORTS[$idx]}"
                body=$(curl -s --noproxy '*' --max-time 2 \
                    "http://127.0.0.1:${port}/nacos/v3/admin/core/state" 2>/dev/null || echo '')
                # Keep the last observed state per node: on timeout this is the
                # exact probe picture (ready / clusterReady / readyReasons /
                # probe.raft.reason) that explains which node was not healthy.
                if [ -n "${COMBO_DIAG_DIR:-}" ]; then
                    printf '%s\n' "$body" > "${COMBO_DIAG_DIR}/node-$((idx+1))/state.last.json" 2>/dev/null || true
                fi
                # Result wrapper: {"code":0,...,"data":{"raftReady":"true",...}}
                # Strict fields are additive; require them so a cluster with a
                # dead member or an unready probe never passes the gate.
                if ! printf '%s' "$body" | grep -q '"raftReady":"true"' \
                    || ! printf '%s' "$body" | grep -q '"ready":"true"' \
                    || ! printf '%s' "$body" | grep -q '"clusterReady":"true"'; then
                    ok=0
                    break
                fi
            done
            [ "$ok" = "1" ] && return 0
            sleep 2; waited=$((waited+2))
        done
        return 1
    }

    # Terminate followers before the Raft leader. Killing the leader while
    # followers are still alive lets a survivor detect leader loss and start a
    # real election after all SDK suites have passed; the Raft health gate then
    # reports a `steady_state_election` blocker for a clean teardown.
    kill_server_pids_leaders_last() {
        local count=${#SERVER_PIDS[@]:-}
        [ "$count" -gt 0 ] || return 0
        local leader_idx=-1 idx pid port body
        # `cmd_sdk_matrix` sets COMBO_MODE per combination; `cmd_sdk_quick`
        # sets MODE. Checking both is essential — otherwise the leader-last
        # ordering silently degrades to killing node 1 (often the leader)
        # first and triggers a spurious steady_state_election on teardown.
        local effective_mode="${COMBO_MODE:-${MODE:-}}"
        if [ "$count" -gt 1 ] && [ "$effective_mode" = "cluster" ]; then
            for idx in 0 1 2; do
                [ "$idx" -lt "$count" ] || break
                port="${CLUSTER_NODE_PORTS[$idx]}"
                body=$(curl -s --noproxy '*' --max-time 1 \
                    "http://127.0.0.1:${port}/nacos/v3/admin/core/state" 2>/dev/null || echo '')
                if printf '%s' "$body" | grep -q "\"raftLeader\":\"$((idx + 1))\""; then
                    leader_idx=$idx
                    break
                fi
            done
            # If the leader could not be queried, stop in reverse node order
            # (node 1, the most frequent leader, goes last).
            [ "$leader_idx" -ge 0 ] || leader_idx=0
        fi
        for idx in $(seq 0 $((count - 1))); do
            [ "$idx" -ne "$leader_idx" ] || continue
            kill "${SERVER_PIDS[$idx]}" 2>/dev/null || true
        done
        if [ "$leader_idx" -ge 0 ]; then
            for idx in $(seq 0 $((count - 1))); do
                [ "$idx" -ne "$leader_idx" ] || continue
                pid="${SERVER_PIDS[$idx]}"
                for _ in 1 2 3 4 5; do
                    kill -0 "$pid" 2>/dev/null || break
                    sleep 0.2
                done
            done
            kill "${SERVER_PIDS[$leader_idx]}" 2>/dev/null || true
        fi
    }

    stop_servers() {
        kill_server_pids_leaders_last
        sleep 2
        # Include the Apollo ports: stop_servers() used to omit 18080/18090/
        # 18100, so a stray loopback listener there survived between combos
        # and kept hijacking the Apollo SDK suite.
        sdk_ports_clear
        SERVER_PIDS=()
    }

    clean_dirs() { # combo
        local combo="$1" d

        # Fresh, run-unique data subtree. Even if an old directory cannot be
        # deleted on macOS, a new combo can never observe its Raft state.
        COMBO_DATA_ROOT="${SDK_DATA_ROOT}/${combo}"
        if [ -e "${COMBO_DATA_ROOT}" ]; then
            rm -rf "${COMBO_DATA_ROOT}" || { fail "clean_dirs: 无法删除 ${COMBO_DATA_ROOT}"; return 1; }
            if [ -e "${COMBO_DATA_ROOT}" ]; then
                fail "clean_dirs: 删除后 ${COMBO_DATA_ROOT} 仍存在"
                return 1
            fi
        fi
        mkdir -p "${COMBO_DATA_ROOT}" || { fail "clean_dirs: 无法创建 ${COMBO_DATA_ROOT}"; return 1; }

        # Legacy fixed data paths are no longer used by the matrix. Clean them
        # best-effort so stale state does not confuse manual inspection, but
        # never let a provenance/xattr failure decide the gate result.
        for d in "${ROOT}/data/sdk-node1" "${ROOT}/data/sdk-node2" "${ROOT}/data/sdk-node3" \
                 "${ROOT}/data/rock-n1" "${ROOT}/data/rock-n2" "${ROOT}/data/rock-n3" \
                 "${ROOT}/data/standalone-store" "${ROOT}/data/batata_rocksdb"; do
            if [ -e "$d" ]; then
                rm -rf "$d" 2>/dev/null || warn "clean_dirs: 旧数据目录 $d 无法删除（已不再使用）"
            fi
        done

        # scan_logs() still reads these fixed log paths. They are symlinks to
        # the run-scoped diagnostics directory so every node's stdout survives
        # the next combo's clean_dirs() and a failed removal must abort instead
        # of letting one combo's errors leak into the next.
        for i in 1 2 3; do
            d="${ROOT}/logs/sdk-node${i}"
            if [ -L "$d" ]; then
                rm -f "$d" || { fail "clean_dirs: 无法删除符号链接 ${d}"; return 1; }
            elif [ -e "$d" ]; then
                rm -rf "$d" || { fail "clean_dirs: 无法删除 ${d}"; return 1; }
            fi
            mkdir -p "$d" || { fail "clean_dirs: 无法创建 ${d}"; return 1; }
            if [ -n "${COMBO_DIAG_DIR:-}" ]; then
                mkdir -p "${COMBO_DIAG_DIR}/node-${i}" || return 1
                ln -sfn "${COMBO_DIAG_DIR}/node-${i}/stdout.log" "${d}/stdout.log" || return 1
            fi
        done
        rm -f "${ROOT}/conf/cluster.conf" || { fail "clean_dirs: 无法清理 conf/cluster.conf"; return 1; }
        return 0
    }

    # Persistent diagnostics for the current combo. Every artefact lives under
    # reports/sdk/<run>/<combo>/diagnostics so neither the next combo's
    # clean_dirs() nor a SIGKILL can destroy the evidence. The fixed
    # logs/sdk-nodeN/stdout.log paths are symlinks into this tree for the
    # existing scan_logs() / raft_health_check.py consumers.
    archive_diagnostics() { # <phase>
        local phase="${1:-unknown}" dir="${COMBO_DIAG_DIR:-}" i port body
        [ -n "$dir" ] || return 0
        local out="${dir}/archive-${phase}"
        mkdir -p "$out" || return 0

        {
            echo "combo=${COMBO_NAME:-unknown}"
            echo "phase=${phase}"
            echo "timestamp=$(date '+%Y-%m-%d %H:%M:%S')"
            echo "commit=$(git -C "${ROOT}" rev-parse --short HEAD 2>/dev/null || echo unknown)"
            echo "mode=${COMBO_MODE:-unknown} platform=${COMBO_PLATFORM:-unknown}"
            echo "pids=${SERVER_PIDS[*]:-}"
        } > "${out}/manifest.txt" 2>/dev/null || true

        [ -n "${COMBO_ARGS:-}" ] && printf '%s\n' "${COMBO_ARGS}" > "${out}/args.txt" 2>/dev/null || true
        [ -f "${ROOT}/conf/cluster.conf" ] && cp "${ROOT}/conf/cluster.conf" "${out}/cluster.conf" 2>/dev/null || true
        ps -Ao pid,ppid,etime,command 2>/dev/null | grep -E 'batata-server|java|mvn' | grep -v grep > "${out}/processes.txt" 2>/dev/null || true
        lsof -nP -iTCP -sTCP:LISTEN 2>/dev/null | grep -E ':(8848|8858|8868|8081|8082|8083|8500|8510|8520|18080|18081|17848|27848|18848|28848|18500|28500|7868)\b' > "${out}/ports.txt" 2>/dev/null || true

        for i in 1 2 3; do
            mkdir -p "${out}/node-${i}"
            # stdout is written directly into the run-scoped tree by the
            # symlink; copy the tail into the phase snapshot as well.
            [ -f "${dir}/node-${i}/stdout.log" ] && \
                tail -300 "${dir}/node-${i}/stdout.log" > "${out}/node-${i}/stdout.tail" 2>/dev/null || true
            [ -d "${dir}/node-${i}/filelogs" ] && \
                cp -R "${dir}/node-${i}/filelogs" "${out}/node-${i}/" 2>/dev/null || true
            # Raft/RocksDB engine logs stay under the run-unique data dir;
            # archive the small LOG files into the report tree too.
            if [ -n "${COMBO_DATA_ROOT:-}" ] && [ -d "${COMBO_DATA_ROOT}/rock-n${i}" ]; then
                find "${COMBO_DATA_ROOT}/rock-n${i}" -name LOG -o -name '*.log' 2>/dev/null \
                    | head -20 | while IFS= read -r f; do
                        cp "$f" "${out}/node-${i}/$(basename "$(dirname "$f")")-$(basename "$f")" 2>/dev/null || true
                    done
            fi
        done

        local ports=()
        if [ "${COMBO_MODE:-}" = "cluster" ]; then
            ports=("${CLUSTER_NODE_PORTS[@]}")
        else
            ports=(8848)
        fi
        for port in "${ports[@]}"; do
            i=1
            if [ "${COMBO_MODE:-}" = "cluster" ]; then
                for idx in 0 1 2; do
                    [ "${CLUSTER_NODE_PORTS[$idx]}" = "$port" ] && i=$((idx + 1))
                done
            fi
            for path in state state/readiness state/servers cluster/health; do
                body=$(curl -s --noproxy '*' --max-time 2 \
                    "http://127.0.0.1:${port}/nacos/v3/admin/core/${path}" 2>/dev/null || echo '')
                [ -n "$body" ] && printf '%s\n' "$body" > "${out}/node-${i}/$(echo "$path" | tr '/' '-').json" 2>/dev/null || true
            done
        done
        log "${COMBO_NAME:-combo}: 诊断归档 ${out}"
        return 0
    }

    print_all_node_tails() { # <lines>
        local lines="${1:-40}" i f
        for i in 1 2 3; do
            f="${COMBO_DIAG_DIR:-}/node-${i}/stdout.log"
            [ -f "$f" ] || continue
            warn "--- node-${i} stdout (tail ${lines}) ---"
            tail -"$lines" "$f" 2>/dev/null || true
        done
    }


    recreate_db() { # platform
        local platform="$1"
        case "$platform" in
            mysql)
                db_exec mysql \
                    -e "DROP DATABASE IF EXISTS batata_sdk_test; CREATE DATABASE batata_sdk_test CHARACTER SET utf8mb4;" \
                    || { fail "MySQL 重建库失败"; return 1; }
                ok "MySQL 库 batata_sdk_test 已重建" ;;
            postgres)
                db_exec postgres -c "DROP DATABASE IF EXISTS batata_sdk_test;" >/dev/null 2>&1
                db_exec postgres -c "CREATE DATABASE batata_sdk_test OWNER postgres;" >/dev/null 2>&1 \
                    || { fail "Postgres 重建库失败"; return 1; }
                ok "Postgres 库 batata_sdk_test 已重建" ;;
        esac
        return 0
    }

    scan_logs() {
        local dirs=("${ROOT}/logs/sdk-node1" "${ROOT}/logs/sdk-node2" "${ROOT}/logs/sdk-node3")
        local pat=' WARN| ERROR|E  *[0-9]* *//|panicked at|stack backtrace|Error: |response 500|\[FATAL\]'
        for d in "${dirs[@]}"; do
            [ -d "$d" ] || continue
            find -L "$d" -maxdepth 1 -type f \( -name '*.log' -o -name 'stdout.log' \) -print0 2>/dev/null \
                | while IFS= read -r -d '' f; do
                    grep -nE "$pat" "$f" 2>/dev/null | sed "s|^|$(basename "$d")/$(basename "$f"):|"
                done
        done
    }

    start_standalone() { # platform_flag..., db_args...
        local args=("$@")
        # Pin the store to this combo's fresh subtree. Without an explicit path
        # the server defaults to `${HOME}/batata`, which is neither cleaned nor
        # unique; on macOS it carries `com.apple.provenance` and RocksDB's
        # `rename(IDENTITY)` can fail with EPERM.
        # BATATA_LOG_DIR isolates the product file log per run/combo/node so
        # three processes never append to the same rotating log.
        mkdir -p "${COMBO_DIAG_DIR}/node-1/filelogs" || true
        BATATA_LOG_DIR="${COMBO_DIAG_DIR}/node-1/filelogs" \
        "${BINARY}" -m standalone -d merged \
            --batata.server.main.port=8848 --batata.console.port=8081 \
            --batata.plugin.consul.enabled=true --batata.plugin.consul.port=8500 \
            --batata.plugin.apollo.enabled=true --batata.plugin.apollo.port=18080 \
            --batata.persistence.embedded.data_dir="${COMBO_DATA_ROOT}/standalone-store" \
            "${args[@]}" \
            > "${ROOT}/logs/sdk-node1/stdout.log" 2>&1 &
        SERVER_PIDS+=("$!")
    }

    start_cluster() {
        local args=("$@")
        # Every node gets its own embedded store, including the external-DB
        # combos: the Raft log is local RocksDB regardless of where the business
        # tables live. A per-combo path is essential here — reusing fixed paths
        # let a stale vote/log from a previous combo survive `rm -rf` failures
        # and prevented leader election (the cluster-mysql gate failure).
        local n_dirs=("${COMBO_DATA_ROOT}/rock-n1" "${COMBO_DATA_ROOT}/rock-n2" "${COMBO_DATA_ROOT}/rock-n3")
        cluster_write_conf "$ROOT"
        local common=(-m cluster --batata.member.list="${CLUSTER_MEMBER_LIST}" --batata.plugin.consul.enabled=true --batata.plugin.apollo.enabled=true "${args[@]}")
        for i in 0 1 2; do
            local deploy=server
            [ "$i" -eq 0 ] && deploy=merged
            local data_arg=(--batata.persistence.embedded.data_dir="${n_dirs[$i]}")
            mkdir -p "${COMBO_DIAG_DIR}/node-$((i+1))/filelogs" || true
            BATATA_LOG_DIR="${COMBO_DIAG_DIR}/node-$((i+1))/filelogs" \
            "${BINARY}" "${common[@]}" -d "$deploy" \
                --batata.server.main.port="${CLUSTER_NODE_PORTS[$i]}" \
                --batata.console.port="${CLUSTER_CONSOLE_PORTS[$i]}" \
                --batata.plugin.consul.port="${CLUSTER_CONSUL_PORTS[$i]}" \
                --batata.plugin.consul.node_name="${CLUSTER_CONSUL_NODE_NAMES[$i]}" \
                --batata.plugin.apollo.port="${CLUSTER_APOLLO_PORTS[$i]}" \
                ${data_arg[@]+"${data_arg[@]}"} \
                > "${ROOT}/logs/sdk-node$((i+1))/stdout.log" 2>&1 &
            SERVER_PIDS+=("$!")
        done
    }

    # --- per-suite report plumbing -------------------------------------
    #
    # Every suite writes its own raw log so gen_sdk_report.sh can parse it in
    # isolation. A single combined log cannot work: it holds Maven's
    # "Tests run:" grand total for both Java suites, and since the parser takes
    # the last one it credited nacos-java with apollo-java's 40 tests instead
    # of its own 539.
    SUITE_RC=0
    SUITE_SECS=0
    run_suite_logged() { # <suite> <logfile> <cmd...>
        local _suite="$1" log="$2"; shift 2
        if ! suite_enabled "$_suite"; then
            : > "$log"
            SUITE_RC=0
            SUITE_SECS=0
            return 0
        fi
        local t0 t1 rc=0
        t0=$(date +%s)
        # `|| rc=$?` (not a bare call): under `set -e` a failing suite would
        # otherwise abort the whole matrix before the remaining combinations
        # ran, which is exactly how one red combination hid five green ones.
        "$@" > "$log" 2>&1 || rc=$?
        t1=$(date +%s)
        SUITE_RC=$rc
        SUITE_SECS=$(( t1 - t0 ))
    }

    # Optional suite filter for plugin-scoped gates. With no --suites option
    # every suite runs (default full-matrix behaviour). When selected, skipped
    # suites leave an empty log and emit no results.tsv rows so the coverage
    # gate can be anchored to the selected subset instead of the full matrix.
    suite_enabled() {
        [ "${#SUITES[@]}" -eq 0 ] && return 0
        local want
        for want in "${SUITES[@]}"; do
            [ "$want" = "$1" ] && return 0
        done
        return 1
    }

    emit_suite_report() { # <suite> <logfile> <combo> <secs>
        suite_enabled "$1" || return 0
        mkdir -p "${SDK_REPORT_DIR}/$3"
        bash "${SCRIPT_DIR}/gen_sdk_report.sh" "$1" "$2" \
            "${SDK_REPORT_DIR}/$3/$1.md" "$3" "${4:-}" \
            >> "${SDK_REPORT_DIR}/results.tsv" 2>/dev/null || true
    }

    print_suite_tail() { # <grep-regex> <logfile>
        # Shows why a suite went red without dumping thousands of lines.
        grep -aE "$1" "$2" | tail -12 || true
    }

    run_combo() {
        local combo="$1" platform="$2" mode="$3"
        local suite_dir="${SDK_REPORT_DIR}/${combo}"
        mkdir -p "${suite_dir}"
        COMBO_NAME="$combo" COMBO_MODE="$mode" COMBO_PLATFORM="$platform"
        COMBO_DIAG_DIR="${suite_dir}/diagnostics"
        mkdir -p "${COMBO_DIAG_DIR}" || { fail "无法创建诊断目录 ${COMBO_DIAG_DIR}"; return 1; }
        log "${combo}: 诊断目录 ${COMBO_DIAG_DIR}"
        # Own every SDK port before starting: a foreign 127.0.0.1 listener
        # beats batata's wildcard bind and silently serves the wrong process.
        sdk_ports_clear
        log "=============== [${combo}] 开始 (mode=${mode}, platform=${platform}) ==============="

        if [ "$platform" != "embedded" ]; then
            recreate_db "$platform" || { stop_servers; return 1; }
        fi
        clean_dirs "$combo" || { stop_servers; return 1; }

        local args=()
        case "$platform" in
            embedded) args+=(--batata.sql.init.platform=embedded) ;;
            mysql)    args+=(--batata.sql.init.platform=mysql "--db-url=mysql://root:devterry@127.0.0.1:3306/batata_sdk_test") ;;
            postgres) args+=(--batata.sql.init.platform=postgresql "--db-url=postgres://postgres:devterry@127.0.0.1:5432/batata_sdk_test") ;;
        esac
        COMBO_ARGS="${args[*]}"
        if [ "$mode" = "standalone" ]; then
            start_standalone "${args[@]}"
        else
            start_cluster "${args[@]}"
        fi

        # Liveness must hold for EVERY node in cluster mode. A dead node3 used
        # to be invisible until the raft wait timed out, with its stdout already
        # deleted by the next combo's clean_dirs().
        if [ "$mode" = "cluster" ]; then
            if ! sdk_wait_for_all_nodes 150; then
                fail "${combo}: 集群节点未全部就绪"
                archive_diagnostics "liveness-timeout"
                print_all_node_tails 60
                stop_servers
                return 1
            fi
            ok "${combo}: 三个节点 (8848/8858/8868) 全部就绪"
        elif ! sdk_wait_for_server "http://127.0.0.1:8848${LIVENESS_PATH}" 150; then
            fail "${combo}: 尚未就绪，日志如下"
            archive_diagnostics "liveness-timeout"
            print_all_node_tails 60
            stop_servers
            return 1
        fi
        ok "${combo}: node1 (8848) 就绪"

        if [ "$mode" = "cluster" ]; then
            if ! sdk_wait_for_raft_ready 60; then
                fail "${combo}: Raft leader 未在 60s 内就绪，日志如下"
                archive_diagnostics "raft-timeout"
                print_all_node_tails 60
                stop_servers
                return 1
            fi
            ok "${combo}: cluster 形成 (raft leader 就绪)"
        fi

        # 8848 liveness only proves the main listener is up. Confirm the
        # Apollo endpoint is batata's too before any suite runs; otherwise a
        # foreign 18080 listener turns 36 openapi cases into a fake regression.
        if ! sdk_ports_verify; then
            fail "${combo}: Apollo 端口未就绪（可能被外部进程占用）"
            archive_diagnostics "ports-not-ready"
            stop_servers
            return 1
        fi
        ok "${combo}: Apollo 端口 18080 由 batata 提供服务"

        log ">>> 初始化管理用户 nacos/nacos"
        "${SCRIPT_DIR}/init-admin.sh" nacos nacos http://127.0.0.1:8848 \
            | sed 's/^/    [init-admin] /'
        sleep 1

        log ">>> 运行 Nacos Java SDK (server=127.0.0.1:8848)"
        run_suite_logged nacos-java "${suite_dir}/nacos-java.log" sdk_run_nacos
        local nacos_rc=$SUITE_RC
        [ "$nacos_rc" -eq 0 ] && ok "Nacos SDK 通过 (${SUITE_SECS}s)" || fail "Nacos SDK 退出码 $nacos_rc"
        print_suite_tail "Tests run:|^\[ERROR\]" "${suite_dir}/nacos-java.log"
        emit_suite_report nacos-java "${suite_dir}/nacos-java.log" "$combo" "$SUITE_SECS"

        log ">>> 运行 Java protocol/wire (non-SDK, Nacos+Apollo)"
        run_suite_logged java-protocol "${suite_dir}/java-protocol.log" sdk_run_java_protocol
        local java_protocol_rc=$SUITE_RC
        [ "$java_protocol_rc" -eq 0 ] && ok "Java protocol 通过 (${SUITE_SECS}s)" || fail "Java protocol 退出码 $java_protocol_rc"
        print_suite_tail "Tests run:|^\[ERROR\]" "${suite_dir}/java-protocol.log"
        emit_suite_report java-protocol "${suite_dir}/java-protocol.log" "$combo" "$SUITE_SECS"

        log ">>> 运行 Nacos Go SDK (server=127.0.0.1:8848)"
        run_suite_logged nacos-go "${suite_dir}/nacos-go.log" sdk_run_nacos_go
        local nacos_go_rc=$SUITE_RC
        [ "$nacos_go_rc" -eq 0 ] && ok "Nacos Go SDK 通过 (${SUITE_SECS}s)" || fail "Nacos Go SDK 退出码 $nacos_go_rc"
        print_suite_tail "^--- FAIL|^FAIL|^ok " "${suite_dir}/nacos-go.log"
        emit_suite_report nacos-go "${suite_dir}/nacos-go.log" "$combo" "$SUITE_SECS"

        log ">>> 运行 Consul Go SDK (addr=127.0.0.1:8500)"
        run_suite_logged consul-go "${suite_dir}/consul-go.log" sdk_run_consul
        local consul_rc=$SUITE_RC
        [ "$consul_rc" -eq 0 ] && ok "Consul SDK 通过 (${SUITE_SECS}s)" || fail "Consul SDK 退出码 $consul_rc"
        print_suite_tail "^--- FAIL|^FAIL|^ok " "${suite_dir}/consul-go.log"
        emit_suite_report consul-go "${suite_dir}/consul-go.log" "$combo" "$SUITE_SECS"

        log ">>> 运行 Consul protocol/wire (non-SDK)"
        run_suite_logged consul-protocol "${suite_dir}/consul-protocol.log" sdk_run_consul_protocol
        local consul_protocol_rc=$SUITE_RC
        [ "$consul_protocol_rc" -eq 0 ] && ok "Consul protocol 通过 (${SUITE_SECS}s)" || fail "Consul protocol 退出码 $consul_protocol_rc"
        print_suite_tail "^--- FAIL|^FAIL|^ok " "${suite_dir}/consul-protocol.log"
        emit_suite_report consul-protocol "${suite_dir}/consul-protocol.log" "$combo" "$SUITE_SECS"

        log ">>> 运行 Apollo Java SDK (meta=127.0.0.1:18080)"
        run_suite_logged apollo-java "${suite_dir}/apollo-java.log" sdk_run_apollo
        local apollo_rc=$SUITE_RC
        [ "$apollo_rc" -eq 0 ] && ok "Apollo SDK 通过 (${SUITE_SECS}s)" || fail "Apollo SDK 退出码 $apollo_rc"
        print_suite_tail "Tests run:|^\[ERROR\]" "${suite_dir}/apollo-java.log"
        emit_suite_report apollo-java "${suite_dir}/apollo-java.log" "$combo" "$SUITE_SECS"

        # The three Rust suites were wired into the matrix later than the Java
        # ones. `SDK_RUN_RUST=0` skips them for runs that only want the legacy
        # coverage, but they are on by default: they exercise batata-client
        # (gRPC naming + config) and the admin APIs, neither of which any other
        # suite touches.
        local batata_rc=0 consul_client_rc=0 maintainer_rc=0
        if [ "${SDK_RUN_RUST:-1}" = "1" ]; then
            log ">>> 运行 batata-client SDK (Rust, 8848)"
            run_suite_logged batata-client "${suite_dir}/batata-client.log" sdk_run_batata_client
            batata_rc=$SUITE_RC
            [ "$batata_rc" -eq 0 ] && ok "batata-client SDK 通过 (${SUITE_SECS}s)" || fail "batata-client SDK 退出码 $batata_rc"
            print_suite_tail "^test result:|^failures:" "${suite_dir}/batata-client.log"
            emit_suite_report batata-client "${suite_dir}/batata-client.log" "$combo" "$SUITE_SECS"

            log ">>> 运行 batata-consul-client SDK (Rust, 8500)"
            run_suite_logged batata-consul-client "${suite_dir}/batata-consul-client.log" sdk_run_batata_consul_client
            consul_client_rc=$SUITE_RC
            [ "$consul_client_rc" -eq 0 ] && ok "batata-consul-client SDK 通过 (${SUITE_SECS}s)" || fail "batata-consul-client SDK 退出码 $consul_client_rc"
            print_suite_tail "^test result:|^failures:" "${suite_dir}/batata-consul-client.log"
            emit_suite_report batata-consul-client "${suite_dir}/batata-consul-client.log" "$combo" "$SUITE_SECS"

            log ">>> 运行 batata-maintainer SDK (Rust, 8848)"
            run_suite_logged batata-maintainer "${suite_dir}/batata-maintainer.log" sdk_run_batata_maintainer
            maintainer_rc=$SUITE_RC
            [ "$maintainer_rc" -eq 0 ] && ok "batata-maintainer SDK 通过 (${SUITE_SECS}s)" || fail "batata-maintainer SDK 退出码 $maintainer_rc"
            print_suite_tail "^test result:|^failures:" "${suite_dir}/batata-maintainer.log"
            emit_suite_report batata-maintainer "${suite_dir}/batata-maintainer.log" "$combo" "$SUITE_SECS"
        else
            warn "${combo}: SDK_RUN_RUST=0，跳过三个 Rust SDK 套件"
        fi

        log ">>> 检查日志目录异常日志"
        local danger_log_scan=0
        while IFS= read -r line; do
            danger_log_scan=1
            warn "  发现异常日志: $line"
        done < <(scan_logs)
        [ "$danger_log_scan" -eq 0 ] && ok "日志目录无异常"

        local all_suites_rc=0
        [ "$nacos_rc" -eq 0 ] && [ "$nacos_go_rc" -eq 0 ] && [ "$consul_rc" -eq 0 ] && [ "$apollo_rc" -eq 0 ] \
            && [ "$java_protocol_rc" -eq 0 ] && [ "$consul_protocol_rc" -eq 0 ] \
            && [ "$batata_rc" -eq 0 ] && [ "$consul_client_rc" -eq 0 ] && [ "$maintainer_rc" -eq 0 ] \
            || all_suites_rc=1

        # Archive while the nodes are still alive: state/readiness/servers
        # snapshots and engine logs are only available before stop_servers().
        # Both success and suite failure are preserved so a later root-cause
        # analysis never has to replay the whole matrix.
        archive_diagnostics "$([ "$all_suites_rc" -eq 0 ] && echo suites-passed || echo suites-failed)"
        if [ "$all_suites_rc" -ne 0 ]; then
            print_all_node_tails 80
        fi
        stop_servers

        echo -e "${CYAN}──── ${combo}: Nacos=$([ $nacos_rc -eq 0 ] && echo PASS || echo FAIL) NacosGo=$([ $nacos_go_rc -eq 0 ] && echo PASS || echo FAIL) Consul=$([ $consul_rc -eq 0 ] && echo PASS || echo FAIL) Apollo=$([ $apollo_rc -eq 0 ] && echo PASS || echo FAIL) Protocol=$([ $java_protocol_rc -eq 0 ] && [ $consul_protocol_rc -eq 0 ] && echo PASS || echo FAIL) batata-client=$([ $batata_rc -eq 0 ] && echo PASS || echo FAIL) consul-client=$([ $consul_client_rc -eq 0 ] && echo PASS || echo FAIL) maintainer=$([ $maintainer_rc -eq 0 ] && echo PASS || echo FAIL) ────${NC}"
        return "$all_suites_rc"
    }

    SERVER_PIDS=()
    LIVENESS_PATH="/nacos/v3/admin/core/state/liveness"

    if [ "$BUILD" = true ]; then
        log "构建 release 二进制..."
        ( cd "${ROOT}" && cargo build --release -p batata-server ) || { fail "构建失败"; return 1; }
    fi
    # [ "${BINARY}`: bash folds a following CJK comma into the name, so `$BINARY，`
    # reads as `BINARY<0xE3>` and dies with "unbound variable" under `set -u`.
    [ -x "${BINARY}" ] || { fail "找不到二进制 ${BINARY}，请先构建或去掉 --no-build"; return 1; }

    # The suite runners read these from the environment. They used to be
    # per-invocation prefixes, which `run_suite_logged` cannot pass through (a
    # shell function is not an executable `env` can call), so export them once.
    # Deliberately NOT quiet. `mvn -q` suppresses Surefire's "Tests run:"
    # summary, which is the only place gen_sdk_report.sh can learn the case
    # count — with -q every Maven suite reports 0/0 and the coverage baseline
    # silently anchors on zero. The log grows by a few MB per suite; that is
    # the price of being able to count.
    : "${MVN_QUIET:=0}";   export MVN_QUIET
    : "${CARGO_QUIET:=1}"; export CARGO_QUIET
    export CONSUL_HTTP_TOKEN=root
    export APOLLO_META="http://127.0.0.1:18080"

    # Reports go under the repo, not /tmp: /tmp is wiped between runs (and
    # across reboots), which is how the previous matrix runs left no artefact
    # to diff against.
    SDK_REPORT_DIR="${ROOT}/reports/sdk/$(date '+%Y%m%d-%H%M%S')"
    mkdir -p "${SDK_REPORT_DIR}"
    : > "${SDK_REPORT_DIR}/results.tsv"

    # Raft state lives in local RocksDB even when business tables are in an
    # external DB. Fixed data paths leaked that state between combos whenever
    # `rm -rf` silently failed (macOS provenance/xattr), which is how a stale
    # T394/T395 vote made cluster-mysql never elect a leader. Give every run
    # its own root and every combo its own subtree so no deletion is required
    # for correctness. Logs stay at the fixed paths because scan_logs() reads
    # them; those are still cleaned with explicit verification.
    SDK_DATA_ROOT="${ROOT}/data/sdk-matrix/$(date '+%Y%m%d-%H%M%S')-$$"
    mkdir -p "${SDK_DATA_ROOT}"
    COMBO_DATA_ROOT=""
    log "SDK 数据目录: ${SDK_DATA_ROOT}"

    log "将执行 ${#COMBOS[@]} 个组合: ${COMBOS[*]}"
    RESULTS=()
    for combo in "${COMBOS[@]}"; do
        # `${SKIP[*]:-}` — the array is empty unless --skip was passed, and
        # `set -u` rejects a bare `${SKIP[*]}` on bash 4.x, which aborted the
        # whole matrix before the first combo ran.
        if [[ " ${SKIP[*]:-} " == *" ${combo} "* ]]; then warn "跳过 ${combo}"; continue; fi
        rc=0
        case "$combo" in
            standalone-rock)     run_combo "$combo" embedded  standalone || rc=$? ;;
            standalone-mysql)    run_combo "$combo" mysql     standalone || rc=$? ;;
            standalone-postgres) run_combo "$combo" postgres  standalone || rc=$? ;;
            cluster-rock)        run_combo "$combo" embedded  cluster || rc=$? ;;
            cluster-mysql)       run_combo "$combo" mysql     cluster || rc=$? ;;
            cluster-postgres)    run_combo "$combo" postgres  cluster || rc=$? ;;
            *) warn "未知组合: $combo"; continue ;;
        esac
        RESULTS+=( "${combo}:$( [ "$rc" -eq 0 ] && echo PASS || echo FAIL )" )
    done

    echo
    log "=========== 测试矩阵结果摘要 ==========="
    local failed=0
    for r in "${RESULTS[@]}"; do
        name="${r%%:*}"; res="${r##*:}"
        [ "$res" = "PASS" ] && c="$GREEN" || c="$RED"
        echo -e "${c}${res}${NC}  ${name}"
        if [ "$res" != "PASS" ]; then
            # Machine-readable, ANSI-free: regression.sh turns these into
            # per-combo blockers, which the coloured line above cannot carry.
            echo "[MATRIX] FAIL ${name}"
            failed=$((failed + 1))
        fi
    done

    # Turn the accumulated per-suite counts into the comparable artefacts:
    # a suites x combinations table, plus a TEST_REPORT.md per SDK suite under
    # sdk-tests/ (only nacos-java ever had one, hand-written and stale).
    if [ ${#RESULTS[@]} -gt 0 ] && [ -s "${SDK_REPORT_DIR}/results.tsv" ]; then
        local order=()
        local r
        for r in "${RESULTS[@]}"; do order+=( "${r%%:*}" ); done
        bash "${SCRIPT_DIR}/gen_sdk_summary.sh" "${SDK_REPORT_DIR}/results.tsv" \
            "${SDK_REPORT_DIR}" "${order[@]}" && \
            log "SDK 报告: ${SDK_REPORT_DIR}/summary.md" || \
            warn "SDK 报告汇总失败（不影响矩阵结论）"
        ln -sfn "${SDK_REPORT_DIR}" "${ROOT}/reports/sdk/latest"
    fi

    # The summary used to be followed by an unconditional `return 0`, so a run
    # where every combo failed still let the gate report PASS.
    if [ "$failed" -gt 0 ]; then
        fail "${failed}/${#RESULTS[@]} 个组合失败"
        return 1
    fi
    return 0
}

# ---------------------------------------------------------------------------
# sdk: dispatcher between --quick and --matrix
# ---------------------------------------------------------------------------
cmd_sdk() {
    local mode="quick"
    local rest=()
    for a in "$@"; do
        case "$a" in
            --quick)  mode="quick" ;;
            --matrix) mode="matrix" ;;
            *)        rest+=("$a") ;;
        esac
    done
    # `${rest[@]+"${rest[@]}"}`: on bash 3.2/4.x an empty array expanded as
    # "${rest[@]}" aborts under `set -u` with "rest[@]: unbound variable", which
    # killed the matrix stage before the first combo whenever no extra args
    # were passed (which is how regression.sh invokes it).
    if [ "$mode" = "matrix" ]; then
        cmd_sdk_matrix ${rest[@]+"${rest[@]}"}
    else
        cmd_sdk_quick ${rest[@]+"${rest[@]}"}
    fi
}

# ---------------------------------------------------------------------------
# console: console datasource E2E (delegates to the kept test_* scripts)
# ---------------------------------------------------------------------------
cmd_console() {
    MODE="${1:-}"

    check_dependency() {
        if ! command -v "$1" &> /dev/null; then
            echo -e "${RED}Error: '$1' is required but not installed.${NC}"
            exit 1
        fi
    }
    RED='\033[0;31m'; GREEN='\033[0;32m'; YELLOW='\033[1;33m'; CYAN='\033[0;36m'; NC='\033[0m'

    check_dependency curl
    check_dependency jq

    if [ -z "$MODE" ]; then
        echo "Usage: $0 console <mode>"
        echo ""
        echo "Available modes:"
        echo "  standalone-embedded    Standalone + RocksDB"
        echo "  standalone-externaldb  Standalone + MySQL/PostgreSQL"
        echo "  cluster-externaldb     Cluster + MySQL/PostgreSQL (3-node)"
        echo "  cluster-embedded       Cluster + Raft+RocksDB (3-node)"
        echo "  all                    Run all modes"
        return 1
    fi

    OVERALL_RESULT=0
    run_test() {
        local script="$1"
        local name="$2"
        echo ""
        echo -e "${CYAN}================================================================${NC}"
        echo -e "${CYAN}  Running: ${name}${NC}"
        echo -e "${CYAN}================================================================${NC}"
        if bash "$script"; then
            echo -e "${GREEN}>>> ${name}: PASSED${NC}"
            return 0
        else
            echo -e "${RED}>>> ${name}: FAILED${NC}"
            return 1
        fi
    }

    case "$MODE" in
        standalone-embedded)
            run_test "${SCRIPT_DIR}/test_standalone_embedded.sh" "Standalone + Embedded" || OVERALL_RESULT=1 ;;
        standalone-externaldb)
            run_test "${SCRIPT_DIR}/test_standalone_externaldb.sh" "Standalone + ExternalDb" || OVERALL_RESULT=1 ;;
        cluster-externaldb)
            run_test "${SCRIPT_DIR}/test_cluster_externaldb.sh" "Cluster + ExternalDb" || OVERALL_RESULT=1 ;;
        cluster-embedded)
            run_test "${SCRIPT_DIR}/test_cluster_embedded.sh" "Cluster + Embedded" || OVERALL_RESULT=1 ;;
        all)
            echo -e "${YELLOW}NOTE: 'all' mode requires servers running for each mode.${NC}"
            run_test "${SCRIPT_DIR}/test_standalone_embedded.sh" "Standalone + Embedded" || OVERALL_RESULT=1
            run_test "${SCRIPT_DIR}/test_standalone_externaldb.sh" "Standalone + ExternalDb" || OVERALL_RESULT=1
            run_test "${SCRIPT_DIR}/test_cluster_externaldb.sh" "Cluster + ExternalDb" || OVERALL_RESULT=1
            run_test "${SCRIPT_DIR}/test_cluster_embedded.sh" "Cluster + Embedded" || OVERALL_RESULT=1 ;;
        *)
            echo -e "${RED}Unknown mode: ${MODE}${NC}"
            return 1 ;;
    esac

    echo ""
    if [ $OVERALL_RESULT -eq 0 ]; then
        echo -e "${GREEN}All test suites passed!${NC}"
    else
        echo -e "${RED}Some test suites failed!${NC}"
    fi
    return $OVERALL_RESULT
}

# ---------------------------------------------------------------------------
# all: full test suite (level: quick|standard|full|sdk)
# ---------------------------------------------------------------------------
cmd_all() {
    LEVEL="${1:-quick}"
    SKIP_BUILD=false
    BINARY="${PROJECT_ROOT}/target/release/batata-server"
    SERVER_PIDS=()
    DOCKER_COMPOSE_STARTED=false
    SDK_DOCKER_STARTED=false
    CLUSTER_CONF_BACKED_UP=false
    OVERALL_EXIT_CODE=0
    STAGE_RESULTS=()

    for arg in "$@"; do
        case "$arg" in
            --skip-build) SKIP_BUILD=true ;;
            --help|-h)
                head -20 "$0" | tail -17
                return 0 ;;
            quick|standard|full|sdk) LEVEL="$arg" ;;
            *)
                echo "Unknown argument: $arg"
                echo "Usage: $0 all [quick|standard|full|sdk] [--skip-build] [--help]"
                return 1 ;;
        esac
    done

    cleanup() {
        log_info "Cleaning up..."
        for pid in "${SERVER_PIDS[@]}"; do
            if kill -0 "$pid" 2>/dev/null; then
                log_info "Stopping server PID ${pid}..."
                kill "$pid" 2>/dev/null || true
                wait "$pid" 2>/dev/null || true
            fi
        done
        SERVER_PIDS=()
        if [ "$DOCKER_COMPOSE_STARTED" = true ]; then
            log_info "Stopping test databases..."
            cd "$PROJECT_ROOT"
            podman compose -f deploy/compose/podman-compose.test.yml down -v 2>/dev/null || true
        fi
        if [ "$SDK_DOCKER_STARTED" = true ]; then
            log_info "Stopping SDK test stack..."
            cd "${PROJECT_ROOT}/sdk-tests"
            podman compose -f deploy/compose/podman-compose.yml down -v 2>/dev/null || true
            cd "$PROJECT_ROOT"
        fi
        rm -rf "${PROJECT_ROOT}/data/test-node"* "${PROJECT_ROOT}/logs/test-node"* 2>/dev/null || true
        if [ "$CLUSTER_CONF_BACKED_UP" = true ] && [ -f "${PROJECT_ROOT}/conf/cluster.conf.bak" ]; then
            mv "${PROJECT_ROOT}/conf/cluster.conf.bak" "${PROJECT_ROOT}/conf/cluster.conf"
            log_info "Restored cluster.conf"
        fi
    }
    trap cleanup EXIT

    start_bg_server() {
        local log_name="$1"
        shift
        local log_file="/tmp/batata_test_${log_name}.log"
        log_info "Starting server (${log_name}): ${BINARY} $*"
        "$BINARY" "$@" > "$log_file" 2>&1 &
        local pid=$!
        SERVER_PIDS+=("$pid")
        log_info "Server started with PID ${pid} (log: ${log_file})"
        echo "$pid"
    }

    stop_bg_server() {
        local pid="$1"
        if kill -0 "$pid" 2>/dev/null; then
            log_info "Stopping server PID ${pid}..."
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
        local new_pids=()
        for p in "${SERVER_PIDS[@]}"; do
            [ "$p" != "$pid" ] && new_pids+=("$p")
        done
        SERVER_PIDS=("${new_pids[@]+"${new_pids[@]}"}")
    }

    init_admin() {
        local server_url="${1:-http://127.0.0.1:8848}"
        if bash "${SCRIPT_DIR}/init-admin.sh" nacos nacos "${server_url}" >/dev/null 2>&1; then
            log_info "Admin user initialized on ${server_url}"
            return 0
        fi
        log_fail "Failed to initialize admin user on ${server_url}"
        return 1
    }

    wait_for_podman_healthy() {
        local service="$1"
        local timeout="${2:-120}"
        local elapsed=0
        log_info "Waiting for Podman container '${service}' to be healthy (timeout=${timeout}s)..."
        while [ $elapsed -lt $timeout ]; do
            local status
            status=$(podman inspect --format='{{.State.Health.Status}}' "$service" 2>/dev/null || echo "not_found")
            if [ "$status" = "healthy" ]; then
                log_info "Podman container '${service}' is healthy (took ${elapsed}s)"
                return 0
            fi
            sleep 5
            elapsed=$((elapsed + 5))
        done
        log_fail "Podman container '${service}' did not become healthy within ${timeout}s"
        return 1
    }

    record_stage() {
        local name="$1"
        local result="$2"
        STAGE_RESULTS+=("${result}:${name}")
    }

    require_cmd() {
        local cmd="$1"
        if ! command -v "$cmd" &>/dev/null; then
            log_fail "Required command not found: ${cmd}"
            return 1
        fi
    }

    run_quick() {
        log_section "Stage: Quick (fmt + clippy + unit tests)"
        cd "$PROJECT_ROOT"
        log_info "Running cargo fmt --all --check..."
        cargo fmt --all --check 2>&1 && log_pass "cargo fmt check" || { log_fail "cargo fmt check — run 'cargo fmt --all' to fix"; return 1; }
        log_info "Running cargo clippy --workspace..."
        cargo clippy --workspace 2>&1 && log_pass "cargo clippy" || { log_fail "cargo clippy"; return 1; }
        log_info "Running cargo test --workspace..."
        cargo test --workspace 2>&1 && log_pass "cargo test --workspace" || { log_fail "cargo test --workspace"; return 1; }
        return 0
    }

    run_standard() {
        log_section "Stage: Standard (standalone embedded E2E)"
        cd "$PROJECT_ROOT"
        if [ "$SKIP_BUILD" = true ] && [ -f "$BINARY" ]; then
            log_info "Skipping build (--skip-build, binary exists)"
        else
            log_info "Building release binary..."
            cargo build --release -p batata-server 2>&1 && log_pass "cargo build --release" || { log_fail "cargo build --release"; return 1; }
        fi
        local pid
        pid=$(start_bg_server "standalone_embedded" --batata.sql.init.platform=embedded)
        if ! wait_for_server "http://127.0.0.1:8081" 90; then
            log_fail "Standalone embedded server failed to start"
            tail -50 /tmp/batata_test_standalone_embedded.log 2>/dev/null || true
            stop_bg_server "$pid"
            return 1
        fi
        init_admin "http://127.0.0.1:8848"
        log_info "Running standalone embedded E2E tests..."
        local test_rc=0
        bash "${SCRIPT_DIR}/test_standalone_embedded.sh" || test_rc=$?
        if [ $test_rc -ne 0 ]; then
            log_fail "Standalone embedded E2E tests failed (exit code: ${test_rc})"
            stop_bg_server "$pid"
            return 1
        fi
        log_pass "Standalone embedded E2E tests completed"
        stop_bg_server "$pid"

        log_info "Starting server with Apollo plugin (embedded mode)..."
        local apollo_pid
        apollo_pid=$(start_bg_server "standalone_apollo_embedded" \
            --batata.sql.init.platform=embedded \
            --batata.plugin.apollo.enabled=true \
            --batata.plugin.apollo.port=18080 \
            --batata.server.main.port=18848 \
            --batata.console.port=18081)
        if ! wait_for_server "http://127.0.0.1:18081" 90; then
            log_fail "Apollo embedded server failed to start"
            tail -50 /tmp/batata_test_standalone_apollo_embedded.log 2>/dev/null || true
            stop_bg_server "$apollo_pid"
            return 1
        fi
        log_info "Waiting for Apollo plugin..."
        for i in $(seq 1 30); do
            curl -s -o /dev/null -w "%{http_code}" "http://127.0.0.1:18080/health" 2>/dev/null | grep -q "200" && break
            sleep 2
        done
        log_info "Running Apollo embedded E2E tests..."
        local apollo_test_rc=0
        APOLLO_PORT=18080 MAIN_PORT=18848 cmd_apollo || apollo_test_rc=$?
        stop_bg_server "$apollo_pid"
        if [ $apollo_test_rc -ne 0 ]; then
            log_fail "Apollo embedded E2E tests failed (exit code: ${apollo_test_rc})"
            return 1
        fi
        log_pass "Apollo embedded E2E tests completed"
        return 0
    }

    run_cluster_embedded() {
        log_section "Stage: Full — Cluster Embedded E2E"
        cd "$PROJECT_ROOT"
        if [ -f "${PROJECT_ROOT}/conf/cluster.conf" ]; then
            cp "${PROJECT_ROOT}/conf/cluster.conf" "${PROJECT_ROOT}/conf/cluster.conf.bak"
            CLUSTER_CONF_BACKED_UP=true
        fi
        cluster_write_conf "${PROJECT_ROOT}"
        local pid1 pid2 pid3
        pid1=$(start_bg_server "cluster_node1" -m cluster --batata.sql.init.platform=embedded \
            --batata.server.main.port=${CLUSTER_NODE_PORTS[0]} --batata.console.port=${CLUSTER_CONSOLE_PORTS[0]} \
            --batata.persistence.embedded.data_dir=data/test-node1 --batata.logs.path=logs/test-node1)
        pid2=$(start_bg_server "cluster_node2" -m cluster --batata.sql.init.platform=embedded \
            --batata.server.main.port=${CLUSTER_NODE_PORTS[1]} --batata.console.port=${CLUSTER_CONSOLE_PORTS[1]} \
            --batata.persistence.embedded.data_dir=data/test-node2 --batata.logs.path=logs/test-node2)
        pid3=$(start_bg_server "cluster_node3" -m cluster --batata.sql.init.platform=embedded \
            --batata.server.main.port=${CLUSTER_NODE_PORTS[2]} --batata.console.port=${CLUSTER_CONSOLE_PORTS[2]} \
            --batata.persistence.embedded.data_dir=data/test-node3 --batata.logs.path=logs/test-node3)
        local all_ready=true
        for port in "${CLUSTER_CONSOLE_PORTS[@]}"; do
            if ! wait_for_server "http://127.0.0.1:${port}" 120; then
                log_fail "Cluster node on console port ${port} failed to start"
                all_ready=false
            fi
        done
        if [ "$all_ready" = false ]; then
            tail -30 /tmp/batata_test_cluster_node1.log 2>/dev/null || true
            stop_bg_server "$pid1"; stop_bg_server "$pid2"; stop_bg_server "$pid3"
            return 1
        fi
        init_admin "http://127.0.0.1:8848"
        log_info "Waiting for Raft leader election (10s)..."
        sleep 10
        log_info "Running cluster embedded E2E tests..."
        local test_rc=0
        bash "${SCRIPT_DIR}/test_cluster_embedded.sh" || test_rc=$?
        stop_bg_server "$pid1"; stop_bg_server "$pid2"; stop_bg_server "$pid3"
        rm -rf "${PROJECT_ROOT}/data/test-node"* "${PROJECT_ROOT}/logs/test-node"* 2>/dev/null || true
        if [ "$CLUSTER_CONF_BACKED_UP" = true ] && [ -f "${PROJECT_ROOT}/conf/cluster.conf.bak" ]; then
            mv "${PROJECT_ROOT}/conf/cluster.conf.bak" "${PROJECT_ROOT}/conf/cluster.conf"
            CLUSTER_CONF_BACKED_UP=false
        fi
        if [ $test_rc -ne 0 ]; then
            log_fail "Cluster embedded E2E tests failed (exit code: ${test_rc})"
            return 1
        fi
        log_pass "Cluster embedded E2E tests completed"
        return 0
    }

    run_standalone_externaldb() {
        log_section "Stage: Full — Standalone ExternalDb E2E (MySQL)"
        cd "$PROJECT_ROOT"
        log_info "Starting MySQL test database..."
        podman compose -f deploy/compose/podman-compose.test.yml up -d mysql-test
        DOCKER_COMPOSE_STARTED=true
        if ! wait_for_podman_healthy "batata-mysql-test" 120; then
            log_fail "MySQL did not become healthy"
            return 1
        fi
        local pid
        pid=$(start_bg_server "standalone_mysql" --db-url "mysql://batata:batata@127.0.0.1:3307/batata_test")
        if ! wait_for_server "http://127.0.0.1:8081" 90; then
            log_fail "Standalone MySQL server failed to start"
            tail -50 /tmp/batata_test_standalone_mysql.log 2>/dev/null || true
            stop_bg_server "$pid"
            return 1
        fi
        init_admin "http://127.0.0.1:8848"
        log_info "Running standalone external DB E2E tests..."
        local test_rc=0
        bash "${SCRIPT_DIR}/test_standalone_externaldb.sh" || test_rc=$?
        stop_bg_server "$pid"
        if [ $test_rc -ne 0 ]; then
            log_fail "Standalone ExternalDb E2E tests failed (exit code: ${test_rc})"
            return 1
        fi
        log_pass "Standalone ExternalDb E2E tests completed"
        return 0
    }

    run_cluster_externaldb() {
        log_section "Stage: Full — Cluster ExternalDb E2E (MySQL)"
        cd "$PROJECT_ROOT"
        if ! podman inspect --format='{{.State.Health.Status}}' "batata-mysql-test" 2>/dev/null | grep -q "healthy"; then
            log_info "Restarting MySQL test database..."
            podman compose -f deploy/compose/podman-compose.test.yml up -d mysql-test
            DOCKER_COMPOSE_STARTED=true
            if ! wait_for_podman_healthy "batata-mysql-test" 120; then
                log_fail "MySQL did not become healthy"
                return 1
            fi
        fi
        if [ -f "${PROJECT_ROOT}/conf/cluster.conf" ] && [ ! -f "${PROJECT_ROOT}/conf/cluster.conf.bak" ]; then
            cp "${PROJECT_ROOT}/conf/cluster.conf" "${PROJECT_ROOT}/conf/cluster.conf.bak"
            CLUSTER_CONF_BACKED_UP=true
        fi
        cluster_write_conf "${PROJECT_ROOT}"
        local db_url="mysql://batata:batata@127.0.0.1:3307/batata_test"
        local pid1 pid2 pid3
        pid1=$(start_bg_server "cluster_mysql_node1" -m cluster --db-url "$db_url" \
            --batata.server.main.port=${CLUSTER_NODE_PORTS[0]} --batata.console.port=${CLUSTER_CONSOLE_PORTS[0]} --batata.logs.path=logs/test-node1)
        pid2=$(start_bg_server "cluster_mysql_node2" -m cluster --db-url "$db_url" \
            --batata.server.main.port=${CLUSTER_NODE_PORTS[1]} --batata.console.port=${CLUSTER_CONSOLE_PORTS[1]} --batata.logs.path=logs/test-node2)
        pid3=$(start_bg_server "cluster_mysql_node3" -m cluster --db-url "$db_url" \
            --batata.server.main.port=${CLUSTER_NODE_PORTS[2]} --batata.console.port=${CLUSTER_CONSOLE_PORTS[2]} --batata.logs.path=logs/test-node3)
        local all_ready=true
        for port in "${CLUSTER_CONSOLE_PORTS[@]}"; do
            if ! wait_for_server "http://127.0.0.1:${port}" 120; then
                log_fail "Cluster MySQL node on console port ${port} failed to start"
                all_ready=false
            fi
        done
        if [ "$all_ready" = false ]; then
            stop_bg_server "$pid1"; stop_bg_server "$pid2"; stop_bg_server "$pid3"
            return 1
        fi
        init_admin "http://127.0.0.1:8848"
        log_info "Waiting for cluster formation (5s)..."
        sleep 5
        log_info "Running cluster external DB E2E tests..."
        local test_rc=0
        bash "${SCRIPT_DIR}/test_cluster_externaldb.sh" || test_rc=$?
        stop_bg_server "$pid1"; stop_bg_server "$pid2"; stop_bg_server "$pid3"
        rm -rf "${PROJECT_ROOT}/logs/test-node"* 2>/dev/null || true
        if [ "$CLUSTER_CONF_BACKED_UP" = true ] && [ -f "${PROJECT_ROOT}/conf/cluster.conf.bak" ]; then
            mv "${PROJECT_ROOT}/conf/cluster.conf.bak" "${PROJECT_ROOT}/conf/cluster.conf"
            CLUSTER_CONF_BACKED_UP=false
        fi
        log_info "Stopping test databases..."
        podman compose -f deploy/compose/podman-compose.test.yml down -v 2>/dev/null || true
        DOCKER_COMPOSE_STARTED=false
        if [ $test_rc -ne 0 ]; then
            log_fail "Cluster ExternalDb E2E tests failed (exit code: ${test_rc})"
            return 1
        fi
        log_pass "Cluster ExternalDb E2E tests completed"
        return 0
    }

    run_sdk() {
        log_section "Stage: SDK (Nacos Java + Consul Go compatibility tests)"
        cd "$PROJECT_ROOT"
        require_cmd podman || return 1
        log_info "Starting SDK test stack (MySQL + Batata + test containers)..."
        cd "${PROJECT_ROOT}/sdk-tests"
        podman compose up -d --build mysql batata
        SDK_DOCKER_STARTED=true
        cd "$PROJECT_ROOT"
        if ! wait_for_podman_healthy "batata-test-server" 180; then
            log_fail "Batata server in SDK podman stack did not become healthy"
            cd "${PROJECT_ROOT}/sdk-tests"
            podman compose logs batata 2>/dev/null | tail -50
            cd "$PROJECT_ROOT"
            return 1
        fi
        log_info "Batata server is healthy in Docker stack"
        local batata_url="http://127.0.0.1:8848"
        init_admin "$batata_url"
        log_info "Running Nacos Java SDK tests..."
        local nacos_rc=0
        cd "${PROJECT_ROOT}/sdk-tests"
        podman compose run --rm nacos-tests || nacos_rc=$?
        cd "$PROJECT_ROOT"
        if [ $nacos_rc -eq 0 ]; then log_pass "Nacos Java SDK tests"; else log_fail "Nacos Java SDK tests (exit code: ${nacos_rc})"; fi
        log_info "Running Consul Go SDK tests..."
        local consul_rc=0
        cd "${PROJECT_ROOT}/sdk-tests"
        podman compose run --rm consul-tests || consul_rc=$?
        cd "$PROJECT_ROOT"
        if [ $consul_rc -eq 0 ]; then log_pass "Consul Go SDK tests"; else log_fail "Consul Go SDK tests (exit code: ${consul_rc})"; fi
        log_info "Running Apollo Java SDK tests..."
        local apollo_rc=0
        cd "${PROJECT_ROOT}/sdk-tests"
        podman compose run --rm apollo-tests || apollo_rc=$?
        cd "$PROJECT_ROOT"
        if [ $apollo_rc -eq 0 ]; then log_pass "Apollo Java SDK tests"; else log_fail "Apollo Java SDK tests (exit code: ${apollo_rc})"; fi
        log_info "Stopping SDK test stack..."
        cd "${PROJECT_ROOT}/sdk-tests"
        podman compose down -v 2>/dev/null || true
        cd "$PROJECT_ROOT"
        SDK_DOCKER_STARTED=false
        if [ $nacos_rc -ne 0 ] || [ $consul_rc -ne 0 ] || [ $apollo_rc -ne 0 ]; then
            return 1
        fi
        log_pass "All SDK compatibility tests completed"
        return 0
    }

    cd "$PROJECT_ROOT"
    RUN_QUICK=true
    RUN_STANDARD=false
    RUN_FULL=false
    RUN_SDK=false
    case "$LEVEL" in
        quick)    ;;
        standard) RUN_STANDARD=true ;;
        full)     RUN_STANDALONE=true; RUN_FULL=true ;;
        sdk)      RUN_STANDARD=true; RUN_FULL=true; RUN_SDK=true ;;
        *)
            echo "Unknown level: $LEVEL"
            echo "Valid levels: quick, standard, full, sdk"
            return 1 ;;
    esac

    if [ "$RUN_QUICK" = true ]; then
        stage_rc=0; run_quick || stage_rc=$?
        if [ $stage_rc -eq 0 ]; then record_stage "Quick (fmt + clippy + unit tests)" "PASS"; else record_stage "Quick (fmt + clippy + unit tests)" "FAIL"; OVERALL_EXIT_CODE=1; fi
    fi
    if [ "$RUN_STANDARD" = true ] && [ "$OVERALL_EXIT_CODE" -eq 0 ]; then
        stage_rc=0; run_standard || stage_rc=$?
        if [ $stage_rc -eq 0 ]; then record_stage "Standard (standalone embedded E2E)" "PASS"; else record_stage "Standard (standalone embedded E2E)" "FAIL"; OVERALL_EXIT_CODE=1; fi
    fi
    if [ "$RUN_FULL" = true ] && [ "$OVERALL_EXIT_CODE" -eq 0 ]; then
        stage_rc=0; run_cluster_embedded || stage_rc=$?
        if [ $stage_rc -eq 0 ]; then record_stage "Full — Cluster Embedded E2E" "PASS"; else record_stage "Full — Cluster Embedded E2E" "FAIL"; OVERALL_EXIT_CODE=1; fi
    fi
    if [ "$RUN_FULL" = true ] && [ "$OVERALL_EXIT_CODE" -eq 0 ]; then
        if command -v podman &>/dev/null; then
            stage_rc=0; run_standalone_externaldb || stage_rc=$?
            if [ $stage_rc -eq 0 ]; then record_stage "Full — Standalone ExternalDb E2E" "PASS"; else record_stage "Full — Standalone ExternalDb E2E" "FAIL"; OVERALL_EXIT_CODE=1; fi
        else
            record_stage "Full — Standalone ExternalDb E2E" "SKIP (Docker not available)"
            log_skip "Standalone ExternalDb E2E skipped — Docker not available"
        fi
    fi
    if [ "$RUN_FULL" = true ] && [ "$OVERALL_EXIT_CODE" -eq 0 ]; then
        if command -v podman &>/dev/null; then
            stage_rc=0; run_cluster_externaldb || stage_rc=$?
            if [ $stage_rc -eq 0 ]; then record_stage "Full — Cluster ExternalDb E2E" "PASS"; else record_stage "Full — Cluster ExternalDb E2E" "FAIL"; OVERALL_EXIT_CODE=1; fi
        else
            record_stage "Full — Cluster ExternalDb E2E" "SKIP (Docker not available)"
            log_skip "Cluster ExternalDb E2E skipped — Docker not available"
        fi
    fi
    if [ "$RUN_SDK" = true ] && [ "$OVERALL_EXIT_CODE" -eq 0 ]; then
        stage_rc=0; run_sdk || stage_rc=$?
        if [ $stage_rc -eq 0 ]; then record_stage "SDK (Nacos Java + Consul Go + Apollo Java)" "PASS"; else record_stage "SDK (Nacos Java + Consul Go + Apollo Java)" "FAIL"; OVERALL_EXIT_CODE=1; fi
    fi

    echo ""
    echo -e "${CYAN}╔══════════════════════════════════════════════════════════════╗${NC}"
    echo -e "${CYAN}║              Test Suite Summary                             ║${NC}"
    echo -e "${CYAN}╠══════════════════════════════════════════════════════════════╣${NC}"
    for entry in "${STAGE_RESULTS[@]}"; do
        result="${entry%%:*}"; name="${entry#*:}"
        case "$result" in
            PASS) echo -e "${CYAN}║${NC}  ${GREEN}PASS${NC}  ${name}" ;;
            FAIL) echo -e "${CYAN}║${NC}  ${RED}FAIL${NC}  ${name}" ;;
            SKIP*) echo -e "${CYAN}║${NC}  ${YELLOW}SKIP${NC}  ${name}" ;;
        esac
    done
    echo -e "${CYAN}╠══════════════════════════════════════════════════════════════╣${NC}"
    if [ "$OVERALL_EXIT_CODE" -eq 0 ]; then
        echo -e "${CYAN}║${NC}  ${GREEN}ALL STAGES PASSED${NC}"
    else
        echo -e "${CYAN}║${NC}  ${RED}SOME STAGES FAILED${NC}"
    fi
    echo -e "${CYAN}╚══════════════════════════════════════════════════════════════╝${NC}"
    echo ""
    return "$OVERALL_EXIT_CODE"
}

# ---------------------------------------------------------------------------
# Dispatch
# ---------------------------------------------------------------------------
usage() {
    cat <<EOF
Usage: $0 <subcommand> [args]

Subcommands:
  separation [main_url] [console_url]   Console/Server route separation test
  apollo [--live]                       Apollo plugin live verification
  sdk [--quick|--matrix]                SDK (Consul Go + Nacos Java + Apollo Java) tests
  console [mode]                        Console datasource E2E
                                        mode: standalone-embedded |
                                              standalone-externaldb |
                                              cluster-externaldb |
                                              cluster-embedded | all
  all [level] [--skip-build]            Full suite (quick|standard|full|sdk)

Examples:
  $0 separation
  $0 apollo --live
  $0 sdk --quick
  $0 sdk --matrix --only cluster-rock
  $0 console cluster-embedded
  $0 all full
EOF
}

CMD="${1:-help}"
shift 2>/dev/null || true
case "$CMD" in
    separation) cmd_separation "$@" ;;
    apollo)     cmd_apollo "$@" ;;
    sdk)        cmd_sdk "$@" ;;
    console)    cmd_console "$@" ;;
    all)        cmd_all "$@" ;;
    help|-h|--help) usage; exit 0 ;;
    *) echo "Unknown subcommand: $CMD"; usage; exit 1 ;;
esac
