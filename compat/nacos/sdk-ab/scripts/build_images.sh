#!/usr/bin/env bash
# Build the two sdk-ab runner images from the UNMODIFIED sdk-tests suites.
# The proxy image is shared with sdk-diff and built by its build_images.sh.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/nacos/sdk-ab"
JAVA_SRC="$REPO/sdk-tests/nacos-java-tests"
GO_SRC="$REPO/sdk-tests/nacos-go-tests"
BUILD_ROOT="$REPO/data/compat-sdk-ab-build"

JAVA_IMAGE="${JAVA_IMAGE:-batata-sdk-ab-java:local}"
GO_IMAGE="${GO_IMAGE:-batata-sdk-ab-go:local}"

echo "=== building ${JAVA_IMAGE} from sdk-tests/nacos-java-tests ==="
JAVA_CTX="$BUILD_ROOT/java"
mkdir -p "$JAVA_CTX"
cp -R "$JAVA_SRC/pom.xml" "$JAVA_SRC/src" "$JAVA_CTX/"
cp "$ASSETS/Containerfile.java" "$JAVA_CTX/Containerfile"
podman build -f "$JAVA_CTX/Containerfile" -t "$JAVA_IMAGE" "$JAVA_CTX"

echo "=== building ${GO_IMAGE} from sdk-tests/nacos-go-tests ==="
GO_CTX="$(mktemp -d "$BUILD_ROOT/go.XXXXXX")"
mkdir -p "$GO_CTX/gomodcache"
# Copy the whole suite except its own build artifacts / local data.
( cd "$GO_SRC" && tar --exclude='data' --exclude='.git' -cf - . ) | ( cd "$GO_CTX" && tar -xf - )
# Pre-seed the module cache from the host so the build is offline-safe
# (container network access to proxy.golang.org is unreliable here).
GOMODCACHE="${GOMODCACHE:-$(go env GOMODCACHE)}"
if [ -d "$GOMODCACHE" ]; then
  echo "  seeding gomodcache from $GOMODCACHE"
  cp -R "$GOMODCACHE/." "$GO_CTX/gomodcache/"
else
  echo "  warning: no host module cache at $GOMODCACHE; container will download" >&2
fi
cp "$ASSETS/Containerfile.go" "$GO_CTX/Containerfile"
podman build -f "$GO_CTX/Containerfile" -t "$GO_IMAGE" "$GO_CTX"

echo "=== checking shared proxy image ==="
podman image exists batata-sdk-diff-proxy:local || {
  echo "proxy image missing; build it first:" >&2
  echo "  bash compat/nacos/sdk-diff/scripts/build_images.sh" >&2
  exit 1
}

echo "=== images ready: ${JAVA_IMAGE}, ${GO_IMAGE}, batata-sdk-diff-proxy:local ==="
