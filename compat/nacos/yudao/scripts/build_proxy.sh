#!/usr/bin/env bash
# Build the versioned compatibility recording proxy image.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
SRC="$REPO/compat/nacos/yudao/proxy"
CTX="$REPO/data/compat-yudao/proxy-build"
IMAGE="${PROXY_IMAGE:-batata-compat-proxy:local}"

mkdir -p "$CTX"
(
  cd "$SRC"
  GOOS=linux GOARCH=arm64 CGO_ENABLED=0 go build -o "$CTX/compat-proxy" .
)
cp "$SRC/Containerfile" "$CTX/Containerfile"
podman build -f "$CTX/Containerfile" -t "$IMAGE" "$CTX"
