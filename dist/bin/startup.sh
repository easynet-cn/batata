#!/bin/bash
# Copyright 2026 Batata Authors
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

# Batata server startup script (release package).
#
# Usage:
#   ./startup.sh                         # standalone + embedded (recommended)
#   ./startup.sh -p mysql                # standalone + external MySQL
#   ./startup.sh -p postgres             # standalone + external PostgreSQL
#   ./startup.sh -C conf/application.yml # explicit config file
#   ./startup.sh -s batata-server        # explicit binary name
#
# All paths resolve from the package root (the parent of this script's dir),
# so the package is self-contained and can be extracted anywhere. This includes
# the console UI assets under <package>/console-ui.

set -euo pipefail

error_exit() {
    echo "ERROR: $1 !!" >&2
    exit 1
}

BASE_DIR=$(cd "$(dirname "$0")/.." && pwd)
BIN_DIR="${BASE_DIR}/bin"
LOG_DIR="${BASE_DIR}/logs"
DATA_DIR="${BASE_DIR}/data"
PID_FILE="${LOG_DIR}/batata.pid"
LOGFILE="${LOG_DIR}/startup.log"

MODE="standalone"
PLATFORM="embedded"
CONFIG_FILE="${BASE_DIR}/conf/application.yml"
SERVER="batata-server"

while getopts ":m:p:C:s:" opt; do
    case "$opt" in
        m) MODE="$OPTARG" ;;
        p) PLATFORM="$OPTARG" ;;
        C) CONFIG_FILE="$OPTARG" ;;
        s) SERVER="$OPTARG" ;;
        :) error_exit "Option -$OPTARG requires a value" ;;
        \?) error_exit "Unknown option: -$OPTARG" ;;
    esac
done

# The release package intentionally supports standalone mode only. Cluster
# deployments use the k8s/compose assets shipped alongside releases.
[ "$MODE" = "standalone" ] || error_exit "Release package supports standalone mode only (got: $MODE). Build from source for cluster deployments."

case "$PLATFORM" in
    embedded|mysql|postgres) ;;
    *) error_exit "Unsupported storage platform: $PLATFORM (expected embedded|mysql|postgres)" ;;
esac

[ -f "$CONFIG_FILE" ] || error_exit "Config file not found: $CONFIG_FILE"

BINARY="${BIN_DIR}/${SERVER}"
[ -x "$BINARY" ] || error_exit "Server binary not executable: $BINARY"

# Refuse to start twice against the same PID file.
if [ -f "$PID_FILE" ]; then
    pid=$(cat "$PID_FILE" 2>/dev/null || true)
    if [ -n "$pid" ] && kill -0 "$pid" 2>/dev/null; then
        error_exit "Batata is already running (PID: $pid). Stop it with bin/shutdown.sh first."
    fi
    rm -f "$PID_FILE"
fi

mkdir -p "$LOG_DIR" "$DATA_DIR"

# Anchor every on-disk path to the package root. The server accepts generic
# --batata.<key>=<value> overrides, so no working-directory assumption remains.
RUN_ARGS="-m standalone -d merged -c ${CONFIG_FILE}"
RUN_ARGS="${RUN_ARGS} --batata.home=${BASE_DIR}"
RUN_ARGS="${RUN_ARGS} --batata.persistence.embedded.data_dir=${DATA_DIR}"
RUN_ARGS="${RUN_ARGS} --batata.logs.path=${LOG_DIR}"
RUN_ARGS="${RUN_ARGS} --batata.console.ui.dir=${BASE_DIR}/console-ui"
RUN_ARGS="${RUN_ARGS} --batata.sql.init.platform=${PLATFORM}"

export RUST_LOG="${RUST_LOG:-info}"
export RUST_BACKTRACE="${RUST_BACKTRACE:-1}"

echo "CMD: ${BINARY} ${RUN_ARGS}" > "$LOGFILE"

nohup "$BINARY" ${RUN_ARGS} >> "$LOGFILE" 2>&1 &
PID=$!
echo "$PID" > "$PID_FILE"

echo "Batata is starting (PID: ${PID}), standalone/${PLATFORM}."
echo "Logs: ${LOGFILE}"
echo "Data: ${DATA_DIR}"

# Wait for liveness (max 60s) so callers can rely on a ready server.
echo -n "Waiting for server to be ready"
for _ in $(seq 1 60); do
    if curl -fsS -o /dev/null http://127.0.0.1:8848/nacos/v3/admin/core/state/liveness 2>/dev/null; then
        echo " ready."
        exit 0
    fi
    echo -n "."
    sleep 1
done

echo ""
echo "WARNING: server did not become ready within 60s. Check ${LOGFILE}." >&2
exit 1
