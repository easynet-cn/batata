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

# Batata server shutdown script (release package).
#
# Only the PID file written by bin/startup.sh is trusted. There is deliberately
# NO process-name lookup: `pgrep -f batata-server` would also match unrelated
# processes (e.g. batata-erp-server) on the same host and kill them.

set -euo pipefail

BASE_DIR=$(cd "$(dirname "$0")/.." && pwd)
PID_FILE="${BASE_DIR}/logs/batata.pid"

if [ ! -f "$PID_FILE" ]; then
    echo "No Batata server is running in this package (PID file not found: ${PID_FILE})." >&2
    exit 1
fi

pid=$(tr -d '[:space:]' < "$PID_FILE" 2>/dev/null || true)
if [ -z "$pid" ]; then
    echo "PID file is empty: ${PID_FILE}" >&2
    rm -f "$PID_FILE"
    exit 1
fi

if ! kill -0 "$pid" 2>/dev/null; then
    echo "Batata (PID: ${pid}) is not running. Cleaning up PID file."
    rm -f "$PID_FILE"
    exit 0
fi

echo "Sending shutdown request to Batata (PID: ${pid})..."
kill "$pid"

# Wait for graceful shutdown (max 30s), then force-kill only this PID.
echo -n "Waiting for shutdown"
for _ in $(seq 1 30); do
    if ! kill -0 "$pid" 2>/dev/null; then
        echo ""
        echo "Batata stopped successfully."
        rm -f "$PID_FILE"
        exit 0
    fi
    echo -n "."
    sleep 1
done

echo ""
echo "WARNING: Batata did not stop within 30s; sending SIGKILL to PID ${pid}." >&2
kill -9 "$pid" 2>/dev/null || true
rm -f "$PID_FILE"
echo "Batata force stopped."
