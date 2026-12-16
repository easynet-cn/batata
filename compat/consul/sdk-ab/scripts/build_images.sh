#!/usr/bin/env bash
# Build the Consul sdk-ab runner image from the UNMODIFIED consul-go-tests suite.
# The batata image is built separately from the repo root Containerfile, and the
# upstream Consul image is pulled as a pinned tag (see gen_compose.py).
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
ASSETS="$REPO/compat/consul/sdk-ab"
GO_SRC="$REPO/sdk-tests/consul-go-tests"
BUILD_ROOT="$REPO/data/compat-consul-sdk-ab-build"

GO_IMAGE="${GO_IMAGE:-batata-sdk-ab-consul-go:local}"
UPSTREAM_IMAGE="${UPSTREAM_IMAGE:-docker.io/hashicorp/consul:2.1.1}"
BATATA_IMAGE="${BATATA_IMAGE:-batata-compat:local}"

mkdir -p "$BUILD_ROOT"
echo "=== building ${GO_IMAGE} from sdk-tests/consul-go-tests ==="
GO_CTX="$(mktemp -d "$BUILD_ROOT/go.XXXXXX")"
mkdir -p "$GO_CTX/gomodcache"
# Copy the whole suite except its own build artifacts / local data.
( cd "$GO_SRC" && tar --exclude='data' --exclude='.git' -cf - . ) | ( cd "$GO_CTX" && tar -xf - )
# Pre-seed the module cache from the host so the build is offline-safe.
GOMODCACHE="${GOMODCACHE:-$(go env GOMODCACHE)}"
if [ -d "$GOMODCACHE" ]; then
  echo "  seeding gomodcache from $GOMODCACHE"
  cp -R "$GOMODCACHE/." "$GO_CTX/gomodcache/"
else
  echo "  warning: no host module cache at $GOMODCACHE; container will download" >&2
fi
cp "$ASSETS/Containerfile.go" "$GO_CTX/Containerfile"
podman build -f "$GO_CTX/Containerfile" -t "$GO_IMAGE" "$GO_CTX"

echo "=== checking required images ==="
for image in "$UPSTREAM_IMAGE" "$BATATA_IMAGE"; do
  podman image exists "$image" || {
    echo "missing image: $image" >&2
    case "$image" in
      *consul*) echo "  podman pull $image" >&2 ;;
      *) echo "  podman build -f Containerfile -t $image .  (from repo root)" >&2 ;;
    esac
    exit 1
  }
done

echo "=== images ready: ${GO_IMAGE}, ${UPSTREAM_IMAGE}, ${BATATA_IMAGE} ==="
