#!/usr/bin/env bash
# Build the Consul wire-A/B recording proxy image. The batata and runner images
# are shared with compat/consul/sdk-ab and must already exist.
set -euo pipefail

REPO=$(cd "$(dirname "$0")/../../../../" && pwd)
PROXY_SRC="$REPO/compat/consul/sdk-diff/proxy"
BUILD_ROOT="$REPO/data/compat-consul-sdk-diff-build"
PROXY_IMAGE="${PROXY_IMAGE:-batata-consul-diff-proxy:local}"
BATATA_IMAGE="${BATATA_IMAGE:-batata-compat:local}"
GO_IMAGE="${GO_IMAGE:-batata-sdk-ab-consul-go:local}"

mkdir -p "$BUILD_ROOT"
echo "=== building ${PROXY_IMAGE} ==="
CTX="$(mktemp -d "$BUILD_ROOT/proxy.XXXXXX")"
cp "$PROXY_SRC/go.mod" "$PROXY_SRC/main.go" "$CTX/"
GOMODCACHE="${GOMODCACHE:-$(go env GOMODCACHE)}"
mkdir -p "$CTX/gomodcache"
if [ -d "$GOMODCACHE" ]; then
  cp -R "$GOMODCACHE/." "$CTX/gomodcache/"
fi
cat > "$CTX/Containerfile" <<'EOF'
FROM golang:1.27-bookworm
WORKDIR /src
COPY go.mod ./
COPY gomodcache/ /go/pkg/mod/
COPY . .
RUN rm -rf /src/gomodcache
RUN CGO_ENABLED=0 go build -o /usr/local/bin/consul-proxy .
FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*
# Capture bind mounts are created by the host runner; run as root so the proxy
# can write into them (the Go builder stage is non-root, the runtime is not).
USER root
COPY --from=0 /usr/local/bin/consul-proxy /usr/local/bin/consul-proxy
ENV CAPTURE_DIR=/captures
EXPOSE 8500
ENTRYPOINT ["/usr/local/bin/consul-proxy"]
EOF
podman build -f "$CTX/Containerfile" -t "$PROXY_IMAGE" "$CTX"

echo "=== checking shared images ==="
for image in "$BATATA_IMAGE" "$GO_IMAGE"; do
  podman image exists "$image" || { echo "missing image: $image" >&2; exit 1; }
done
echo "=== images ready: ${PROXY_IMAGE} ==="
