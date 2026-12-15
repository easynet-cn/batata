#!/usr/bin/env bash
# Build the two images the SDK differential harness needs:
#   - the recording proxy (Nacos HTTP + gRPC)
#   - the curated scenario runner (official Nacos Java SDK)
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/nacos/sdk-diff"
PROXY_SRC="$ASSETS/proxy"
SCEN_SRC="$ASSETS/scenarios"
BUILD_ROOT="$REPO/data/compat-sdk-diff-build"

PROXY_IMAGE="${PROXY_IMAGE:-batata-sdk-diff-proxy:local}"
RUNNER_IMAGE="${RUNNER_IMAGE:-batata-sdk-diff-runner:local}"

echo "=== building ${PROXY_IMAGE} ==="
PROXY_CTX="$BUILD_ROOT/proxy"
mkdir -p "$PROXY_CTX"
(
  cd "$PROXY_SRC"
  GOOS=linux GOARCH=arm64 CGO_ENABLED=0 go build -o "$PROXY_CTX/compat-proxy" .
)
cp "$PROXY_SRC/Containerfile" "$PROXY_CTX/Containerfile"
podman build -f "$PROXY_CTX/Containerfile" -t "$PROXY_IMAGE" "$PROXY_CTX"

echo "=== building ${RUNNER_IMAGE} ==="
(
  cd "$SCEN_SRC"
  mvn -q -B -DskipTests package
)
RUNNER_CTX="$BUILD_ROOT/runner"
mkdir -p "$RUNNER_CTX"
cp "$SCEN_SRC/target/sdk-diff-scenarios.jar" "$RUNNER_CTX/"
cp "$SCEN_SRC/Containerfile" "$RUNNER_CTX/Containerfile"
podman build -f "$RUNNER_CTX/Containerfile" -t "$RUNNER_IMAGE" "$RUNNER_CTX"

echo "=== images ready: ${PROXY_IMAGE}, ${RUNNER_IMAGE} ==="
